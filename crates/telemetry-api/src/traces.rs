use serde::Deserialize;
use serde_json::{Map, Value};

use tinyobserve_telemetry::{Cursor, Span, Trace, TracePage, TraceQuery, TraceSummary};

use crate::session::unhex;
use crate::{BadRequest, attribute, hex, key_values_json, nanos, parse_cursor};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TracesRequest {
    start_unix_nano: Value,
    end_unix_nano: Value,
    service: Option<String>,
    operation: Option<String>,
    min_duration_nanos: Option<Value>,
    #[serde(default)]
    attributes: Map<String, Value>,
    #[serde(default)]
    errors_only: bool,
    limit: Option<usize>,
    cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TraceRequest {
    #[serde(default)]
    trace_id: Value,
}

pub(crate) fn parse_traces_request(
    body: &[u8],
) -> Result<(TraceQuery, Option<usize>, Option<Cursor>), BadRequest> {
    let request: TracesRequest = serde_json::from_slice(body)?;
    let attributes = request
        .attributes
        .into_iter()
        .map(|(key, value)| attribute(&key, value).map(|value| (key, value)))
        .collect::<Result<Vec<_>, _>>()?;
    let after = request
        .cursor
        .map(|text| parse_cursor(&text).ok_or(BadRequest::Cursor))
        .transpose()?;
    let query = TraceQuery {
        start_unix_nano: nanos(&request.start_unix_nano, "start_unix_nano")?,
        end_unix_nano: nanos(&request.end_unix_nano, "end_unix_nano")?,
        service: request.service,
        operation: request.operation,
        min_duration_nanos: request
            .min_duration_nanos
            .map(|value| nanos(&value, "min_duration_nanos"))
            .transpose()?,
        attributes,
        errors_only: request.errors_only,
    };
    Ok((query, request.limit, after))
}

pub(crate) fn parse_trace_request(body: &[u8]) -> Result<Vec<u8>, BadRequest> {
    let request: TraceRequest = serde_json::from_slice(body)?;
    request
        .trace_id
        .as_str()
        .filter(|text| text.len() == 32)
        .and_then(unhex)
        .ok_or(BadRequest::TraceId)
}

fn summary_json(summary: &TraceSummary, incomplete: bool) -> serde_json::Map<String, Value> {
    let root = summary
        .root
        .as_ref()
        .map(|root| serde_json::json!({ "service": root.service, "name": root.name }));
    let Value::Object(map) = serde_json::json!({
        "trace_id": hex(&summary.trace_id),
        "start_unix_nano": summary.start_unix_nano.to_string(),
        "duration_nanos": summary.duration_nanos.to_string(),
        "span_count": summary.span_count,
        "error": summary.error,
        "root": root,
        "incomplete": incomplete,
    }) else {
        unreachable!("json! of an object is an object")
    };
    map
}

fn span_json(span: &Span) -> Value {
    let events: Vec<Value> = span
        .events
        .iter()
        .map(|event| {
            serde_json::json!({
                "time_unix_nano": event.time_unix_nano.to_string(),
                "name": event.name,
                "attributes": key_values_json(&event.attributes),
            })
        })
        .collect();
    let links: Vec<Value> = span
        .links
        .iter()
        .map(|link| {
            serde_json::json!({
                "trace_id": hex(&link.trace_id),
                "span_id": hex(&link.span_id),
                "trace_state": link.trace_state,
                "attributes": key_values_json(&link.attributes),
                "flags": link.flags,
            })
        })
        .collect();
    serde_json::json!({
        "trace_id": hex(&span.trace_id),
        "span_id": hex(&span.span_id),
        "parent_span_id": hex(&span.parent_span_id),
        "trace_state": span.trace_state,
        "flags": span.flags,
        "name": span.name,
        "kind": span.kind,
        "start_time_unix_nano": span.start_time_unix_nano.to_string(),
        "end_time_unix_nano": span.end_time_unix_nano.to_string(),
        "status_code": span.status_code,
        "status_message": span.status_message,
        "attributes": key_values_json(&span.attributes),
        "events": events,
        "links": links,
        "resource_attributes": key_values_json(&span.resource_attributes),
        "scope_name": &*span.scope_name,
        "scope_version": &*span.scope_version,
    })
}

pub(crate) fn encode_trace_page(page: TracePage, max_bytes: usize) -> Vec<u8> {
    crate::encode_capped(
        br#"{"traces":["#,
        &page.traces,
        &page.cursors,
        page.next,
        max_bytes,
        |summary| Value::Object(summary_json(summary, summary.incomplete)),
    )
}

const SPANS_OPEN: &[u8] = br#","spans":["#;
const SPANS_CLOSE: &[u8] = b"]}";

/// The summary object without its closing brace, ready for the spans to be appended.
fn trace_header(summary: &TraceSummary, incomplete: bool, truncated: bool) -> Vec<u8> {
    let mut json = summary_json(summary, incomplete);
    json.insert("truncated".into(), Value::Bool(truncated));
    let mut out = serde_json::to_vec(&Value::Object(json)).unwrap_or_default();
    out.pop();
    out
}

/// Keeps the longest prefix of spans that fits `max_bytes`, possibly none, and shortens the
/// root names if the header alone does not fit.
pub(crate) fn encode_trace(mut trace: Trace, max_bytes: usize) -> Vec<u8> {
    let overhead = SPANS_OPEN.len() + SPANS_CLOSE.len();
    let mut blank = trace.summary.clone();
    if let Some(root) = &mut blank.root {
        root.name.clear();
        root.service = root.service.as_ref().map(|_| String::new());
    }
    let fixed = trace_header(&blank, false, false).len() + overhead;
    let mut worst = trace_header(&trace.summary, false, false).len() + overhead;
    if worst > max_bytes {
        // ponytail: conservative /6 cut, measure the escaped length if names matter at the cap
        let cut = max_bytes.saturating_sub(fixed) / 2 / 6;
        if let Some(root) = &mut trace.summary.root {
            root.name.truncate(root.name.floor_char_boundary(cut));
            if let Some(service) = &mut root.service {
                service.truncate(service.floor_char_boundary(cut));
            }
        }
        worst = trace_header(&trace.summary, false, false).len() + overhead;
    }

    let mut spans = Vec::new();
    let mut kept = 0;
    for span in &trace.spans {
        let mark = spans.len();
        if kept > 0 {
            spans.push(b',');
        }
        let mut writer = crate::Bounded {
            out: &mut spans,
            limit: max_bytes.saturating_sub(worst),
        };
        if serde_json::to_writer(&mut writer, &span_json(span)).is_err() {
            spans.truncate(mark);
            break;
        }
        kept += 1;
    }
    trace.spans.truncate(kept);

    let mut out = trace_header(&trace.summary, trace.incomplete(), trace.truncated());
    out.extend_from_slice(SPANS_OPEN);
    out.extend_from_slice(&spans);
    out.extend_from_slice(SPANS_CLOSE);
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tinyobserve_telemetry::{AnyValue, KeyValue, SpanEvent, SpanLink, TraceRoot};

    use super::*;

    fn parse(body: &str) -> Result<(TraceQuery, Option<usize>, Option<Cursor>), BadRequest> {
        parse_traces_request(body.as_bytes())
    }

    #[test]
    fn minimal_body() {
        let (query, limit, after) = parse(r#"{"start_unix_nano":1,"end_unix_nano":"2"}"#).unwrap();
        assert_eq!((query.start_unix_nano, query.end_unix_nano), (1, 2));
        assert!(query.service.is_none() && query.operation.is_none());
        assert!(query.min_duration_nanos.is_none() && !query.errors_only);
        assert!(query.attributes.is_empty());
        assert!(limit.is_none() && after.is_none());
    }

    #[test]
    fn full_body() {
        let (query, limit, after) = parse(
            r#"{"start_unix_nano":1,"end_unix_nano":2,"service":"api","operation":"GET /",
                "min_duration_nanos":"500","errors_only":true,"limit":5,"cursor":"10.3",
                "attributes":{"http.route":"/cart","n":7,"ok":true}}"#,
        )
        .unwrap();
        assert_eq!(query.service.as_deref(), Some("api"));
        assert_eq!(query.operation.as_deref(), Some("GET /"));
        assert_eq!(query.min_duration_nanos, Some(500));
        assert!(query.errors_only);
        assert_eq!(
            query.attributes,
            [
                ("http.route".to_owned(), AnyValue::String("/cart".into())),
                ("n".to_owned(), AnyValue::Int(7)),
                ("ok".to_owned(), AnyValue::Bool(true)),
            ]
        );
        assert_eq!(limit, Some(5));
        assert_eq!(
            after,
            Some(Cursor {
                time_unix_nano: 10,
                sequence: 3
            })
        );
    }

    #[test]
    fn rejects_bad_requests() {
        let rest = r#""start_unix_nano":1,"end_unix_nano":2"#;
        for extra in [
            r#""nope":1"#,
            r#""cursor":"abc""#,
            r#""cursor":"1.""#,
            r#""min_duration_nanos":-1"#,
            r#""min_duration_nanos":"x""#,
            r#""min_duration_nanos":1.5"#,
            r#""errors_only":"yes""#,
            r#""limit":-1"#,
            r#""attributes":{"a":null}"#,
            r#""attributes":{"a":[1]}"#,
            r#""attributes":{"a":{}}"#,
        ] {
            assert!(parse(&format!("{{{rest},{extra}}}")).is_err(), "{extra}");
        }
        assert!(parse(r#"{"start_unix_nano":1}"#).is_err());
        assert!(parse("not json").is_err());
    }

    fn id(body: &str) -> Result<Vec<u8>, BadRequest> {
        parse_trace_request(body.as_bytes())
    }

    #[test]
    fn trace_id_must_be_32_hex_characters() {
        assert_eq!(
            id(r#"{"trace_id":"0123456789abcdef0123456789ABCDEF"}"#).unwrap(),
            [
                0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab,
                0xcd, 0xef
            ]
        );
        for body in [
            format!(r#"{{"trace_id":"{}"}}"#, "a".repeat(31)),
            format!(r#"{{"trace_id":"{}"}}"#, "a".repeat(33)),
            format!(r#"{{"trace_id":"{}g"}}"#, "a".repeat(31)),
            r#"{"trace_id":12}"#.to_owned(),
            r#"{"trace_id":null}"#.to_owned(),
            "{}".to_owned(),
        ] {
            assert!(matches!(id(&body), Err(BadRequest::TraceId)), "{body}");
        }
        assert!(id(r#"{"trace_id":"00000000000000000000000000000000","x":1}"#).is_err());
        assert!(id("not json").is_err());
    }

    fn summary(root: Option<TraceRoot>, incomplete: bool) -> TraceSummary {
        TraceSummary {
            trace_id: vec![0xab; 16],
            start_unix_nano: 9007199254740993,
            duration_nanos: 5,
            span_count: 2,
            error: true,
            root,
            incomplete,
        }
    }

    #[test]
    fn page_encodes_strings_hex_and_the_cursor() {
        let root = TraceRoot {
            service: None,
            name: "GET /".into(),
        };
        let json: Value = serde_json::from_slice(&encode_trace_page(
            TracePage {
                traces: vec![summary(Some(root), false), summary(None, true)],
                cursors: vec![
                    Cursor {
                        time_unix_nano: 5,
                        sequence: 7,
                    },
                    Cursor {
                        time_unix_nano: 4,
                        sequence: 6,
                    },
                ],
                next: Some(Cursor {
                    time_unix_nano: 5,
                    sequence: 7,
                }),
            },
            usize::MAX,
        ))
        .unwrap();
        assert_eq!(json["next_cursor"], "5.7");
        assert_eq!(
            json["traces"][0],
            serde_json::json!({
                "trace_id": "ab".repeat(16),
                "start_unix_nano": "9007199254740993",
                "duration_nanos": "5",
                "span_count": 2,
                "error": true,
                "root": {"service": null, "name": "GET /"},
                "incomplete": false,
            })
        );
        assert_eq!(json["traces"][1]["root"], Value::Null);
        assert_eq!(json["traces"][1]["incomplete"], true);
        let last: Value = serde_json::from_slice(&encode_trace_page(
            TracePage {
                traces: Vec::new(),
                cursors: Vec::new(),
                next: None,
            },
            usize::MAX,
        ))
        .unwrap();
        assert_eq!(last, serde_json::json!({"traces": [], "next_cursor": null}));
    }

    fn cursor(n: u64) -> Cursor {
        Cursor {
            time_unix_nano: n,
            sequence: n,
        }
    }

    fn named(name: &str) -> TraceSummary {
        summary(
            Some(TraceRoot {
                service: None,
                name: name.into(),
            }),
            false,
        )
    }

    fn encoded(traces: &[TraceSummary], next: Option<Cursor>, max_bytes: usize) -> Vec<u8> {
        let cursors = (1..=traces.len() as u64).map(cursor).collect();
        encode_trace_page(
            TracePage {
                traces: traces.to_vec(),
                cursors,
                next,
            },
            max_bytes,
        )
    }

    fn parsed(body: &[u8]) -> Value {
        serde_json::from_slice(body).unwrap()
    }

    #[test]
    fn page_under_the_cap_is_encoded_whole() {
        let traces = [named("a"), named("b")];
        for next in [None, Some(cursor(9))] {
            let expected = serde_json::json!({
                "traces": traces.iter().map(|s| Value::Object(summary_json(s, s.incomplete))).collect::<Vec<_>>(),
                "next_cursor": next.map(|c| format!("{}.{}", c.time_unix_nano, c.sequence)),
            });
            assert_eq!(parsed(&encoded(&traces, next, 1 << 20)), expected);
        }
    }

    #[test]
    fn cap_counts_the_trailing_cursor_exactly() {
        let long = "x".repeat(200);
        let traces = [named(&long), named(&long), named(&long)];
        let two = encoded(&traces[..2], Some(cursor(2)), usize::MAX);

        assert_eq!(parsed(&encoded(&traces, None, two.len())), parsed(&two));
        let short = parsed(&encoded(&traces, None, two.len() - 1));
        assert_eq!(short["traces"].as_array().unwrap().len(), 1);
        assert_eq!(short["next_cursor"], "1.1");
    }

    #[test]
    fn last_item_uses_the_store_cursor() {
        let long = "x".repeat(200);
        let traces = [named(&long), named(&long)];
        let full = encoded(&traces, None, usize::MAX);

        let kept = parsed(&encoded(&traces, None, full.len()));
        assert_eq!(kept["traces"].as_array().unwrap().len(), 2);
        assert_eq!(kept["next_cursor"], Value::Null);
        let cut = parsed(&encoded(&traces, None, full.len() - 1));
        assert_eq!(cut["traces"].as_array().unwrap().len(), 1);
        assert_eq!(cut["next_cursor"], "1.1");
    }

    #[test]
    fn an_oversized_first_summary_is_sent_alone_with_its_cursor() {
        // intentional, same as log search: the first item is always kept so paging progresses
        let traces = [named(&"x".repeat(200)), named("b")];
        let body = parsed(&encoded(&traces, None, 10));
        assert_eq!(body["traces"].as_array().unwrap().len(), 1);
        assert_eq!(body["next_cursor"], "1.1");
    }

    fn span() -> Span {
        Span {
            trace_id: vec![0xab; 16],
            span_id: vec![1; 8],
            parent_span_id: Vec::new(),
            trace_state: "k=v".into(),
            flags: 1,
            name: "op".into(),
            kind: 2,
            start_time_unix_nano: 10,
            end_time_unix_nano: 20,
            attributes: vec![KeyValue {
                key: "a".into(),
                value: Some(AnyValue::Int(1)),
            }],
            events: vec![SpanEvent {
                time_unix_nano: 12,
                name: "e".into(),
                attributes: Vec::new(),
            }],
            links: vec![SpanLink {
                trace_id: vec![2; 16],
                span_id: vec![3; 8],
                trace_state: String::new(),
                attributes: Vec::new(),
                flags: 0,
            }],
            status_code: 2,
            status_message: "boom".into(),
            resource_attributes: Arc::from(vec![KeyValue {
                key: "service.name".into(),
                value: Some(AnyValue::String("svc".into())),
            }]),
            scope_name: "scope".into(),
            scope_version: "1".into(),
        }
    }

    #[test]
    fn trace_encodes_its_spans_and_truncation() {
        let root = TraceRoot {
            service: Some("svc".into()),
            name: "op".into(),
        };
        let trace = Trace {
            summary: summary(Some(root), false),
            spans: vec![span()],
        };
        let json: Value = serde_json::from_slice(&encode_trace(trace, usize::MAX)).unwrap();
        assert_eq!(json["truncated"], true);
        assert_eq!(json["incomplete"], true);
        assert_eq!(json["root"]["service"], "svc");
        assert_eq!(
            json["spans"][0],
            serde_json::json!({
                "trace_id": "ab".repeat(16),
                "span_id": "01".repeat(8),
                "parent_span_id": "",
                "trace_state": "k=v",
                "flags": 1,
                "name": "op",
                "kind": 2,
                "start_time_unix_nano": "10",
                "end_time_unix_nano": "20",
                "status_code": 2,
                "status_message": "boom",
                "attributes": {"a": 1},
                "events": [{"time_unix_nano": "12", "name": "e", "attributes": {}}],
                "links": [{
                    "trace_id": "02".repeat(16),
                    "span_id": "03".repeat(8),
                    "trace_state": "",
                    "attributes": {},
                    "flags": 0,
                }],
                "resource_attributes": {"service.name": "svc"},
                "scope_name": "scope",
                "scope_version": "1",
            })
        );
    }

    #[test]
    fn a_whole_trace_is_not_truncated() {
        let trace = Trace {
            summary: TraceSummary {
                span_count: 1,
                ..summary(None, false)
            },
            spans: vec![span()],
        };
        let json: Value = serde_json::from_slice(&encode_trace(trace, usize::MAX)).unwrap();
        assert_eq!(json["truncated"], false);
        assert_eq!(json["incomplete"], false);
    }

    fn trace_of(count: u8, name: &str) -> Trace {
        let mut summary = summary(
            Some(TraceRoot {
                service: Some("svc".into()),
                name: "root".into(),
            }),
            false,
        );
        summary.span_count = u64::from(count);
        Trace {
            summary,
            spans: (1..=count)
                .map(|i| Span {
                    span_id: vec![i; 8],
                    name: name.into(),
                    ..span()
                })
                .collect(),
        }
    }

    fn span_ids(json: &Value) -> Vec<String> {
        json["spans"]
            .as_array()
            .unwrap()
            .iter()
            .map(|span| span["span_id"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn trace_under_the_cap_encodes_whole() {
        let trace = trace_of(3, "op");
        let mut expected = summary_json(&trace.summary, trace.incomplete());
        expected.insert("truncated".into(), Value::Bool(trace.truncated()));
        expected.insert(
            "spans".into(),
            Value::Array(trace.spans.iter().map(span_json).collect()),
        );
        let body = encode_trace(trace, 1 << 20);
        assert_eq!(parsed(&body), Value::Object(expected));
    }

    #[test]
    fn trace_cap_keeps_the_earliest_prefix_that_fits() {
        let trace = trace_of(3, "op");
        let full = encode_trace(trace.clone(), usize::MAX);
        let fit = parsed(&encode_trace(trace.clone(), full.len()));
        assert_eq!(span_ids(&fit).len(), 3);
        assert_eq!(
            (&fit["truncated"], &fit["incomplete"]),
            (&false.into(), &false.into())
        );

        let body = encode_trace(trace.clone(), full.len() - 1);
        assert!(body.len() < full.len());
        let cut = parsed(&body);
        let ids = span_ids(&cut);
        assert!(ids.len() < 3);
        let all = span_ids(&parsed(&full));
        assert_eq!(ids, all[..ids.len()]);
        assert_eq!(
            (&cut["truncated"], &cut["incomplete"]),
            (&true.into(), &true.into())
        );
        assert_eq!(cut["span_count"], 3);
    }

    #[test]
    fn trace_cap_below_one_span_keeps_none() {
        let trace = trace_of(2, "op");
        let header = encode_trace(
            Trace {
                spans: Vec::new(),
                ..trace.clone()
            },
            usize::MAX,
        )
        .len();
        let body = encode_trace(trace, header);
        assert!(body.len() <= header);
        let json = parsed(&body);
        assert_eq!(json["spans"], serde_json::json!([]));
        assert_eq!(json["truncated"], true);
    }

    #[test]
    fn trace_cap_measures_escaped_span_names() {
        let trace = trace_of(2, &"\u{1}".repeat(500));
        let one = encode_trace(
            Trace {
                spans: trace.spans[..1].to_vec(),
                ..trace.clone()
            },
            usize::MAX,
        );
        let body = encode_trace(trace, one.len() + 10);
        assert!(body.len() <= one.len() + 10);
        assert_eq!(span_ids(&parsed(&body)).len(), 1);
    }

    #[test]
    fn oversized_root_names_are_cut_to_fit() {
        let mut trace = trace_of(2, &"\u{1}".repeat(2000));
        trace.summary.root = Some(TraceRoot {
            service: Some("s".repeat(100_000)),
            name: "\u{1}".repeat(100_000),
        });
        let original = trace.summary.root.clone().unwrap();
        let body = encode_trace(trace, 10_000);
        assert!(body.len() <= 10_000);
        let json = parsed(&body);
        assert_eq!(json["spans"], serde_json::json!([]));
        assert_eq!(json["truncated"], true);
        let name = json["root"]["name"].as_str().unwrap();
        let service = json["root"]["service"].as_str().unwrap();
        assert!(name.len() < original.name.len() && original.name.starts_with(name));
        assert!(service.len() < 100_000 && original.service.unwrap().starts_with(service));
    }
}
