use std::fmt::Write;

use serde::Deserialize;
use serde_json::{Map, Number, Value};

use tinyobserve_telemetry::{AnyValue, Cursor, KeyValue, LogRecord, Page, Query, Severity};

mod config;
mod metrics;
mod server;
mod session;
mod traces;

pub use config::{Config, ConfigError};

#[derive(Debug, thiserror::Error)]
pub(crate) enum BadRequest {
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("{0} must be an integer or a decimal string")]
    Timestamp(&'static str),
    #[error("attribute {0} must be a string, a boolean or a number")]
    Attribute(String),
    #[error("cursor is malformed")]
    Cursor,
    #[error("trace_id must be 32 hex characters")]
    TraceId,
}
pub use server::{run, serve};

/// Looks up a static asset by exact path: its body and content type.
pub type Assets = fn(&str) -> Option<(&'static [u8], &'static str)>;

/// Why listing the Alert states failed.
#[derive(Debug, thiserror::Error)]
pub enum AlertsError {
    #[error("alert store failed: {0}")]
    Store(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("alerts encoding failed: {0}")]
    Encode(#[source] serde_json::Error),
}

/// Lists the Monitors with their Alert states: Ok is the JSON body.
pub trait Alerts: Send + Sync + 'static {
    fn list(&self) -> impl Future<Output = Result<Vec<u8>, AlertsError>> + Send;
}

pub const MAX_BODY_BYTES: usize = 64 << 10;

/// Most bytes of a log search, trace search or trace get response body. A single first search
/// item that does not fit alone is still returned alone; a trace get may keep no span.
pub const MAX_RESPONSE_BYTES: usize = 4 << 20;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchRequest {
    start_unix_nano: Value,
    end_unix_nano: Value,
    service: Option<String>,
    min_severity: Option<Severity>,
    #[serde(default)]
    attributes: Map<String, Value>,
    text: Option<String>,
    limit: Option<usize>,
    cursor: Option<String>,
}

fn decimal(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn nanos(value: &Value, name: &'static str) -> Result<u64, BadRequest> {
    match value {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => decimal(text),
        _ => None,
    }
    .ok_or(BadRequest::Timestamp(name))
}

fn attribute(key: &str, value: Value) -> Result<AnyValue, BadRequest> {
    match value {
        Value::String(text) => Ok(AnyValue::String(text)),
        Value::Bool(flag) => Ok(AnyValue::Bool(flag)),
        Value::Number(number) => Ok(number.as_i64().map_or_else(
            || AnyValue::Double(number.as_f64().unwrap_or_default()),
            AnyValue::Int,
        )),
        _ => Err(BadRequest::Attribute(key.to_owned())),
    }
}

/// The cursor is client-readable and forgeable by design: the range filter still applies,
/// so a forged cursor reveals nothing outside the requested range.
fn parse_cursor(text: &str) -> Option<Cursor> {
    let (time, sequence) = text.split_once('.')?;
    Some(Cursor {
        time_unix_nano: decimal(time)?,
        sequence: decimal(sequence)?,
    })
}

fn parse_request(body: &[u8]) -> Result<(Query, Option<usize>, Option<Cursor>), BadRequest> {
    let request: SearchRequest = serde_json::from_slice(body)?;
    let attributes = request
        .attributes
        .into_iter()
        .map(|(key, value)| attribute(&key, value).map(|value| (key, value)))
        .collect::<Result<Vec<_>, _>>()?;
    let after = request
        .cursor
        .map(|text| parse_cursor(&text).ok_or(BadRequest::Cursor))
        .transpose()?;
    let query = Query {
        start_unix_nano: nanos(&request.start_unix_nano, "start_unix_nano")?,
        end_unix_nano: nanos(&request.end_unix_nano, "end_unix_nano")?,
        service: request.service,
        min_severity_number: request.min_severity.map(Severity::number),
        attributes,
        text: request.text,
    };
    Ok((query, request.limit, after))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

fn any_json(value: &AnyValue) -> Value {
    match value {
        AnyValue::Empty => Value::Null,
        AnyValue::String(text) => Value::String(text.clone()),
        AnyValue::Bool(flag) => Value::Bool(*flag),
        AnyValue::Int(number) => Value::from(*number),
        AnyValue::Double(number) => Number::from_f64(*number).map_or(Value::Null, Value::Number),
        AnyValue::Array(items) => Value::Array(items.iter().map(any_json).collect()),
        AnyValue::KeyValueList(pairs) => key_values_json(pairs),
        AnyValue::Bytes(bytes) => Value::String(hex(bytes)),
    }
}

/// Duplicate keys keep the last value.
fn key_values_json(pairs: &[KeyValue]) -> Value {
    Value::Object(
        pairs
            .iter()
            .map(|pair| {
                (
                    pair.key.clone(),
                    pair.value.as_ref().map_or(Value::Null, any_json),
                )
            })
            .collect(),
    )
}

fn log_json(record: &LogRecord) -> Value {
    serde_json::json!({
        "time_unix_nano": record.time_unix_nano.to_string(),
        "observed_time_unix_nano": record.observed_time_unix_nano.to_string(),
        "severity_number": record.severity_number,
        "severity_text": record.severity_text,
        "body": record.body.as_ref().map_or(Value::Null, any_json),
        "attributes": key_values_json(&record.attributes),
        "resource_attributes": key_values_json(&record.resource_attributes),
        "scope_name": &*record.scope_name,
        "scope_version": &*record.scope_version,
        "trace_id": hex(&record.trace_id),
        "span_id": hex(&record.span_id),
        "flags": record.flags,
    })
}

const LOGS_HEAD: &[u8] = br#"{"logs":["#;
const TAIL_HEAD: &[u8] = br#"],"next_cursor":"#;

fn cursor_text(cursor: Cursor) -> String {
    format!("{}.{}", cursor.time_unix_nano, cursor.sequence)
}

/// Bytes after the last record: the cursor field and the closing brace.
fn tail_len(next: Option<Cursor>) -> usize {
    let cursor = next.map_or(4, |cursor| cursor_text(cursor).len() + 2);
    TAIL_HEAD.len() + cursor + 1
}

/// Appends to `out` until the buffer would pass `limit`, so a record too big for the cap is
/// never fully serialized.
struct Bounded<'a> {
    out: &'a mut Vec<u8>,
    limit: usize,
}

impl std::io::Write for Bounded<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.out.len() + buf.len() > self.limit {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        self.out.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Cuts the page before the record that would pass `max_bytes`, except the first record,
/// which is always kept so a search progresses.
fn encode_page(page: Page, max_bytes: usize) -> Vec<u8> {
    encode_capped(
        LOGS_HEAD,
        &page.records,
        &page.cursors,
        page.next,
        max_bytes,
        log_json,
    )
}

fn encode_capped<T>(
    head: &[u8],
    items: &[T],
    cursors: &[Cursor],
    mut next: Option<Cursor>,
    max_bytes: usize,
    json: impl Fn(&T) -> Value,
) -> Vec<u8> {
    assert_eq!(
        items.len(),
        cursors.len(),
        "a store must give one cursor per record"
    );
    let mut out = head.to_vec();
    for (i, (item, cursor)) in items.iter().zip(cursors).enumerate() {
        let mark = out.len();
        if i > 0 {
            out.push(b',');
        }
        let tail = tail_len(if i + 1 == items.len() {
            next
        } else {
            Some(*cursor)
        });
        let limit = if i == 0 {
            usize::MAX
        } else {
            max_bytes.saturating_sub(tail)
        };
        let mut writer = Bounded {
            out: &mut out,
            limit,
        };
        if serde_json::to_writer(&mut writer, &json(item)).is_err() {
            out.truncate(mark);
            next = i.checked_sub(1).map(|kept| cursors[kept]).or(next);
            break;
        }
    }
    out.extend_from_slice(TAIL_HEAD);
    match next {
        Some(cursor) => {
            out.push(b'"');
            out.extend_from_slice(cursor_text(cursor).as_bytes());
            out.push(b'"');
        }
        None => out.extend_from_slice(b"null"),
    }
    out.push(b'}');
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn alerts_store_error_keeps_its_cause() {
        use std::error::Error;
        let err = AlertsError::Store("disk full".into());
        assert_eq!(err.to_string(), "alert store failed: disk full");
        assert_eq!(err.source().unwrap().to_string(), "disk full");
    }

    fn parse(body: &str) -> Result<(Query, Option<usize>, Option<Cursor>), BadRequest> {
        parse_request(body.as_bytes())
    }

    #[test]
    fn minimal_body() {
        let (query, limit, after) = parse(r#"{"start_unix_nano":1,"end_unix_nano":"2"}"#).unwrap();
        assert_eq!((query.start_unix_nano, query.end_unix_nano), (1, 2));
        assert!(query.service.is_none() && query.text.is_none());
        assert!(query.min_severity_number.is_none() && query.attributes.is_empty());
        assert!(limit.is_none() && after.is_none());
    }

    #[test]
    fn full_body() {
        let (query, limit, after) = parse(
            r#"{"start_unix_nano":1,"end_unix_nano":2,"service":"api","min_severity":"warn",
                "attributes":{"a":"x","b":true,"c":7,"d":1.5},"text":"boom","limit":5,
                "cursor":"10.3"}"#,
        )
        .unwrap();
        assert_eq!(query.service.as_deref(), Some("api"));
        assert_eq!(query.min_severity_number, Some(13));
        assert_eq!(query.text.as_deref(), Some("boom"));
        assert_eq!(
            query.attributes,
            [
                ("a".to_owned(), AnyValue::String("x".into())),
                ("b".to_owned(), AnyValue::Bool(true)),
                ("c".to_owned(), AnyValue::Int(7)),
                ("d".to_owned(), AnyValue::Double(1.5)),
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
    fn every_severity_maps_to_its_number() {
        for (name, number) in [
            ("trace", 1),
            ("debug", 5),
            ("info", 9),
            ("warn", 13),
            ("error", 17),
            ("fatal", 21),
        ] {
            let body =
                format!(r#"{{"start_unix_nano":1,"end_unix_nano":2,"min_severity":"{name}"}}"#);
            assert_eq!(parse(&body).unwrap().0.min_severity_number, Some(number));
        }
    }

    #[test]
    fn rejects_bad_requests() {
        let rest = r#""start_unix_nano":1,"end_unix_nano":2"#;
        for extra in [
            r#""nope":1"#,
            r#""min_severity":"loud""#,
            r#""attributes":{"a":null}"#,
            r#""attributes":{"a":[1]}"#,
            r#""attributes":{"a":{}}"#,
            r#""cursor":"abc""#,
            r#""cursor":"1.""#,
            r#""cursor":"-1.2""#,
            r#""limit":-1"#,
        ] {
            assert!(parse(&format!("{{{rest},{extra}}}")).is_err(), "{extra}");
        }
        assert!(matches!(parse("not json"), Err(BadRequest::Json(_))));
        assert!(parse(r#"{"end_unix_nano":2}"#).is_err());
    }

    #[test]
    fn timestamps_are_exact_as_integers_and_strings() {
        for value in ["9007199254740993", r#""9007199254740993""#] {
            let body = format!(r#"{{"start_unix_nano":{value},"end_unix_nano":{value}}}"#);
            assert_eq!(parse(&body).unwrap().0.start_unix_nano, 9007199254740993);
        }
        for value in [
            "9223372036854775807",
            r#""9223372036854775807""#,
            "18446744073709551615",
            r#""18446744073709551615""#,
        ] {
            let body = format!(r#"{{"start_unix_nano":1,"end_unix_nano":{value}}}"#);
            assert!(parse(&body).is_ok(), "{value}");
        }
    }

    #[test]
    fn bad_timestamps_are_refused() {
        for value in [
            "-1",
            "1.5",
            r#""12a""#,
            "1e30",
            r#""-1""#,
            r#""""#,
            r#""+1""#,
            "18446744073709551616",
            "null",
            "true",
        ] {
            let body = format!(r#"{{"start_unix_nano":{value},"end_unix_nano":2}}"#);
            let err = parse(&body).unwrap_err();
            assert!(
                err.to_string().contains("start_unix_nano"),
                "{value}: {err}"
            );
        }
    }

    #[test]
    fn numbers_keep_their_json_type() {
        let (query, ..) =
            parse(r#"{"start_unix_nano":1,"end_unix_nano":2,"attributes":{"i":200,"d":2.0}}"#)
                .unwrap();
        assert_eq!(query.attributes[0].1, AnyValue::Double(2.0));
        assert_eq!(query.attributes[1].1, AnyValue::Int(200));
    }

    fn record() -> LogRecord {
        LogRecord {
            time_unix_nano: 9007199254740993,
            observed_time_unix_nano: i64::MAX as u64 - 1,
            severity_number: 9,
            severity_text: "INFO".into(),
            body: None,
            attributes: Vec::new(),
            resource_attributes: Arc::from(Vec::new()),
            scope_name: "lib".into(),
            scope_version: "1.0".into(),
            trace_id: vec![0xab, 0x01],
            span_id: vec![0xcd],
            flags: 3,
        }
    }

    fn kv(key: &str, value: Option<AnyValue>) -> KeyValue {
        KeyValue {
            key: key.into(),
            value,
        }
    }

    fn cursors_of(records: &[LogRecord]) -> Vec<Cursor> {
        records
            .iter()
            .zip(0..)
            .map(|(r, sequence)| Cursor {
                time_unix_nano: r.time_unix_nano,
                sequence,
            })
            .collect()
    }

    fn encode_capped(records: Vec<LogRecord>, next: Option<Cursor>, max: usize) -> Vec<u8> {
        let cursors = cursors_of(&records);
        encode_page(
            Page {
                records,
                cursors,
                next,
            },
            max,
        )
    }

    fn encode(records: Vec<LogRecord>, next: Option<Cursor>) -> Value {
        serde_json::from_slice(&encode_capped(records, next, usize::MAX)).unwrap()
    }

    fn previous_encoding(records: &[LogRecord], next: Option<Cursor>) -> Vec<u8> {
        let logs: Vec<Value> = records.iter().map(log_json).collect();
        let next_cursor = next.map(cursor_text);
        serde_json::to_vec(&serde_json::json!({ "logs": logs, "next_cursor": next_cursor }))
            .unwrap()
    }

    fn with_body(time: u64, len: usize, ch: char) -> LogRecord {
        let mut log = record();
        log.time_unix_nano = time;
        log.body = Some(AnyValue::String(ch.to_string().repeat(len)));
        log
    }

    #[test]
    fn encodes_a_log_with_exact_times_and_hex_ids() {
        let json = encode(vec![record()], None);
        let log = &json["logs"][0];
        assert_eq!(log["time_unix_nano"], "9007199254740993");
        assert_eq!(log["observed_time_unix_nano"], "9223372036854775806");
        assert_eq!(log["trace_id"], "ab01");
        assert_eq!(log["span_id"], "cd");
        assert_eq!(log["severity_number"], 9);
        assert_eq!(log["severity_text"], "INFO");
        assert_eq!(log["scope_name"], "lib");
        assert_eq!(log["scope_version"], "1.0");
        assert_eq!(log["flags"], 3);
        assert!(log["body"].is_null());
        assert!(json["next_cursor"].is_null());
    }

    fn every_kind_record() -> LogRecord {
        let body = AnyValue::Array(vec![
            AnyValue::Empty,
            AnyValue::String("s".into()),
            AnyValue::Bool(true),
            AnyValue::Int(-5),
            AnyValue::Double(1.5),
            AnyValue::Double(f64::NAN),
            AnyValue::Double(f64::INFINITY),
            AnyValue::Bytes(vec![0xff, 0x00]),
            AnyValue::KeyValueList(vec![
                kv("k", Some(AnyValue::Int(1))),
                kv("k", Some(AnyValue::Int(2))),
                kv("none", None),
            ]),
        ]);
        let mut log = record();
        log.body = Some(body);
        log.attributes = vec![kv("a", Some(AnyValue::Bool(false)))];
        log.resource_attributes =
            Arc::from(vec![kv("service.name", Some(AnyValue::String("x".into())))]);
        log
    }

    #[test]
    fn encodes_every_value_kind() {
        let json = encode(vec![every_kind_record()], None);
        let log = &json["logs"][0];
        assert_eq!(
            log["body"],
            serde_json::json!([
                null, "s", true, -5, 1.5, null, null, "ff00", {"k": 2, "none": null}
            ])
        );
        assert_eq!(log["attributes"], serde_json::json!({"a": false}));
        assert_eq!(
            log["resource_attributes"],
            serde_json::json!({"service.name": "x"})
        );
    }

    #[test]
    fn under_the_cap_is_byte_identical_to_the_previous_encoding() {
        let records = vec![every_kind_record(), record()];
        let next = Some(Cursor {
            time_unix_nano: 12,
            sequence: 4,
        });
        for next in [next, None] {
            assert_eq!(
                encode_capped(records.clone(), next, usize::MAX),
                previous_encoding(&records, next)
            );
        }
    }

    #[test]
    fn exact_fit_is_accepted_and_one_byte_over_is_not() {
        let records: Vec<_> = (1..=3).map(|t| with_body(t, 1000, 'a')).collect();
        let cursors = cursors_of(&records);
        let two = previous_encoding(&records[..2], Some(cursors[1]));
        assert_eq!(encode_capped(records.clone(), None, two.len()), two);

        let cut = encode_capped(records.clone(), None, two.len() - 1);
        assert_eq!(cut, previous_encoding(&records[..1], Some(cursors[0])));
        assert!(cut.len() < two.len());
    }

    #[test]
    fn last_record_uses_the_store_cursor_in_its_fit_check() {
        let records: Vec<_> = (1..=2).map(|t| with_body(t, 1000, 'a')).collect();
        let cursors = cursors_of(&records);
        let full = previous_encoding(&records, None);
        assert_eq!(encode_capped(records.clone(), None, full.len()), full);
        assert_eq!(
            encode_capped(records.clone(), None, full.len() - 1),
            previous_encoding(&records[..1], Some(cursors[0]))
        );
    }

    #[test]
    #[should_panic(expected = "one cursor per record")]
    fn mismatched_cursors_are_refused() {
        let records = vec![record(), record()];
        let cursors = cursors_of(&records[..1]);
        encode_page(
            Page {
                records,
                cursors,
                next: None,
            },
            usize::MAX,
        );
    }

    #[test]
    fn oversized_first_record_is_sent_alone() {
        let records = vec![with_body(1, 5000, 'a'), with_body(2, 10, 'b')];
        let cursors = cursors_of(&records);
        let body = encode_capped(records, None, 1000);
        assert!(body.len() > 1000);
        let json: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["logs"].as_array().unwrap().len(), 1);
        assert_eq!(json["next_cursor"], cursor_text(cursors[0]));
    }

    #[test]
    fn escaped_bodies_are_measured_encoded() {
        let records: Vec<_> = (1..=2).map(|t| with_body(t, 1000, '\u{1}')).collect();
        let cursors = cursors_of(&records);
        let cap = 8000;
        let body = encode_capped(records, None, cap);
        let json: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["logs"].as_array().unwrap().len(), 1);
        assert_eq!(json["next_cursor"], cursor_text(cursors[0]));
        assert!(body.len() <= cap);
    }

    #[test]
    fn next_cursor_is_time_dot_sequence() {
        let next = Cursor {
            time_unix_nano: 12,
            sequence: 4,
        };
        assert_eq!(encode(Vec::new(), Some(next))["next_cursor"], "12.4");
    }
}
