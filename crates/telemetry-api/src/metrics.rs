use serde::Deserialize;
use serde_json::{Map, Number, Value};

use tinyobserve_telemetry::{Aggregation, MetricNames, MetricQuery, MetricResult, MetricTags};

use crate::{BadRequest, any_json, attribute, nanos};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MetricsRequest {
    name: String,
    start_unix_nano: Value,
    end_unix_nano: Value,
    step_nanos: Value,
    aggregation: Aggregation,
    #[serde(default)]
    attributes: Map<String, Value>,
    #[serde(default)]
    by: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NamesRequest {
    start_unix_nano: Value,
    end_unix_nano: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TagsRequest {
    name: String,
    start_unix_nano: Value,
    end_unix_nano: Value,
}

pub(crate) fn parse_metrics_request(body: &[u8]) -> Result<MetricQuery, BadRequest> {
    let request: MetricsRequest = serde_json::from_slice(body)?;
    let attributes = request
        .attributes
        .into_iter()
        .map(|(key, value)| attribute(&key, value).map(|value| (key, value)))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(MetricQuery {
        name: request.name,
        start_unix_nano: nanos(&request.start_unix_nano, "start_unix_nano")?,
        end_unix_nano: nanos(&request.end_unix_nano, "end_unix_nano")?,
        step_nanos: nanos(&request.step_nanos, "step_nanos")?,
        attributes,
        by: request.by,
        aggregation: request.aggregation,
    })
}

pub(crate) fn parse_names_request(body: &[u8]) -> Result<(u64, u64), BadRequest> {
    let request: NamesRequest = serde_json::from_slice(body)?;
    Ok((
        nanos(&request.start_unix_nano, "start_unix_nano")?,
        nanos(&request.end_unix_nano, "end_unix_nano")?,
    ))
}

pub(crate) fn parse_tags_request(body: &[u8]) -> Result<(String, u64, u64), BadRequest> {
    let request: TagsRequest = serde_json::from_slice(body)?;
    Ok((
        request.name,
        nanos(&request.start_unix_nano, "start_unix_nano")?,
        nanos(&request.end_unix_nano, "end_unix_nano")?,
    ))
}

pub(crate) fn encode_metrics(result: MetricResult) -> Vec<u8> {
    let timestamps: Vec<Value> = result
        .timestamps_unix_nano
        .iter()
        .map(|time| Value::String(time.to_string()))
        .collect();
    let groups: Vec<Value> = result
        .groups
        .iter()
        .map(|group| {
            let labels: Map<String, Value> = group
                .labels
                .iter()
                .map(|(key, value)| (key.clone(), value.as_ref().map_or(Value::Null, any_json)))
                .collect();
            let values: Vec<Value> = group
                .values
                .iter()
                .map(|value| {
                    value
                        .and_then(Number::from_f64)
                        .map_or(Value::Null, Value::Number)
                })
                .collect();
            serde_json::json!({ "labels": labels, "values": values })
        })
        .collect();
    serde_json::to_vec(&serde_json::json!({ "timestamps_unix_nano": timestamps, "groups": groups }))
        .unwrap_or_default()
}

pub(crate) fn encode_names(names: MetricNames) -> Vec<u8> {
    let metrics: Vec<_> = names
        .metrics
        .iter()
        .map(|m| {
            serde_json::json!({
                "name": m.name,
                "kind": m.kind.as_str(),
                "unit": m.unit,
                "series": m.series,
            })
        })
        .collect();
    serde_json::to_vec(&serde_json::json!({ "metrics": metrics, "truncated": names.truncated }))
        .unwrap_or_default()
}

pub(crate) fn encode_tags(tags: MetricTags) -> Vec<u8> {
    let listed: Vec<_> = tags
        .tags
        .iter()
        .map(|tag| {
            let values: Vec<_> = tag
                .values
                .iter()
                .map(|v| serde_json::json!({ "value": any_json(&v.value), "series": v.series }))
                .collect();
            serde_json::json!({
                "key": tag.key,
                "kind": tag.kind.as_str(),
                "value_count": tag.value_count,
                "values": values,
            })
        })
        .collect();
    serde_json::to_vec(&serde_json::json!({ "series": tags.series, "tags": listed }))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use tinyobserve_telemetry::{
        AnyValue, MetricGroup, MetricName, MetricNameKind, Tag, TagKind, TagValue,
    };

    use super::*;

    const RANGE: &str = r#""name":"m","start_unix_nano":1,"end_unix_nano":2,"step_nanos":1"#;

    fn parse(extra: &str) -> Result<MetricQuery, BadRequest> {
        parse_metrics_request(format!("{{{RANGE},{extra}}}").as_bytes())
    }

    #[test]
    fn minimal_body() {
        let query = parse(r#""aggregation":"sum""#).unwrap();
        assert_eq!(query.name, "m");
        assert_eq!(
            (query.start_unix_nano, query.end_unix_nano, query.step_nanos),
            (1, 2, 1)
        );
        assert!(query.attributes.is_empty() && query.by.is_empty());
        assert_eq!(query.aggregation, Aggregation::Sum);
    }

    #[test]
    fn full_body() {
        let query =
            parse(r#""aggregation":"p95","attributes":{"a":"x","n":7},"by":["host","region"]"#)
                .unwrap();
        assert_eq!(query.aggregation, Aggregation::P95);
        assert_eq!(
            query.attributes,
            [
                ("a".to_owned(), AnyValue::String("x".into())),
                ("n".to_owned(), AnyValue::Int(7)),
            ]
        );
        assert_eq!(query.by, ["host", "region"]);
    }

    #[test]
    fn every_aggregation_name_parses() {
        for (name, expected) in [
            ("sum", Aggregation::Sum),
            ("avg", Aggregation::Avg),
            ("min", Aggregation::Min),
            ("max", Aggregation::Max),
            ("last", Aggregation::Last),
            ("rate", Aggregation::Rate),
            ("p50", Aggregation::P50),
            ("p95", Aggregation::P95),
            ("p99", Aggregation::P99),
        ] {
            let query = parse(&format!(r#""aggregation":"{name}""#)).unwrap();
            assert_eq!(query.aggregation, expected);
        }
    }

    #[test]
    fn any_quantile_parses_and_is_range_checked() {
        let query = parse(r#""aggregation":{"quantile":0.75}"#).unwrap();
        let Aggregation::Quantile(q) = query.aggregation else {
            panic!("expected a quantile");
        };
        assert_eq!(q, tinyobserve_telemetry::Quantile::try_from(0.75).unwrap());
        let err = parse(r#""aggregation":{"quantile":2}"#).unwrap_err();
        assert!(err.to_string().contains("quantile must be from 0 to 1"));
    }

    #[test]
    fn rejects_bad_requests() {
        for extra in [
            r#""aggregation":"sum","nope":1"#,
            r#""aggregation":"median""#,
            r#""aggregation":"SUM""#,
            r#""aggregation":"sum","attributes":{"a":{"b":1}}"#,
            r#""aggregation":"sum","attributes":{"a":[1]}"#,
            r#""aggregation":"sum","by":[1]"#,
            r#""aggregation":"sum","by":"host""#,
        ] {
            assert!(parse(extra).is_err(), "{extra}");
        }
        assert!(parse("").is_err());
        let missing_name =
            r#"{"start_unix_nano":1,"end_unix_nano":2,"step_nanos":1,"aggregation":"sum"}"#;
        assert!(parse_metrics_request(missing_name.as_bytes()).is_err());
        assert!(parse_metrics_request(b"not json").is_err());
    }

    #[test]
    fn bad_steps_are_refused() {
        for step in ["-1", "1.5", r#""abc""#, r#""-1""#, "null", "1e3"] {
            let body = format!(
                r#"{{"name":"m","start_unix_nano":1,"end_unix_nano":2,"step_nanos":{step},"aggregation":"sum"}}"#
            );
            let err = parse_metrics_request(body.as_bytes()).unwrap_err();
            assert!(err.to_string().contains("step_nanos"), "{step}: {err}");
        }
    }

    #[test]
    fn timestamps_and_steps_are_exact_as_integers_and_strings() {
        for value in ["9007199254740993", r#""9007199254740993""#] {
            let body = format!(
                r#"{{"name":"m","start_unix_nano":{value},"end_unix_nano":{value},"step_nanos":{value},"aggregation":"sum"}}"#
            );
            let query = parse_metrics_request(body.as_bytes()).unwrap();
            assert_eq!(query.start_unix_nano, 9007199254740993);
            assert_eq!(query.step_nanos, 9007199254740993);
        }
    }

    #[test]
    fn names_request_parses_both_timestamp_forms() {
        let body = br#"{"start_unix_nano":1,"end_unix_nano":"9007199254740993"}"#;
        assert_eq!(parse_names_request(body).unwrap(), (1, 9007199254740993));
        assert!(parse_names_request(br#"{"start_unix_nano":1}"#).is_err());
        assert!(parse_names_request(br#"{"start_unix_nano":1,"end_unix_nano":2,"x":1}"#).is_err());
    }

    #[test]
    fn tags_request_parses_both_timestamp_forms() {
        let body = br#"{"name":"m","start_unix_nano":1,"end_unix_nano":"9007199254740993"}"#;
        assert_eq!(
            parse_tags_request(body).unwrap(),
            ("m".to_owned(), 1, 9007199254740993)
        );
    }

    #[test]
    fn tags_request_refuses_a_missing_name_and_unknown_fields() {
        assert!(parse_tags_request(br#"{"start_unix_nano":1,"end_unix_nano":2}"#).is_err());
        let extra = br#"{"name":"m","start_unix_nano":1,"end_unix_nano":2,"x":1}"#;
        assert!(parse_tags_request(extra).is_err());
    }

    #[test]
    fn encodes_tags_with_exact_ints() {
        let json: Value = serde_json::from_slice(&encode_tags(MetricTags {
            series: 3,
            tags: vec![Tag {
                key: "n".into(),
                kind: TagKind::Point,
                value_count: 5,
                values: vec![TagValue {
                    value: AnyValue::Int(9007199254740993),
                    series: 2,
                }],
            }],
        }))
        .unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "series": 3,
                "tags": [{
                    "key": "n",
                    "kind": "point",
                    "value_count": 5,
                    "values": [{"value": 9007199254740993_i64, "series": 2}]
                }]
            })
        );
        assert_eq!(
            serde_json::to_string(&json["tags"][0]["values"][0]["value"]).unwrap(),
            "9007199254740993"
        );
    }

    fn encode(result: MetricResult) -> Value {
        serde_json::from_slice(&encode_metrics(result)).unwrap()
    }

    #[test]
    fn encodes_exact_timestamps_and_null_values() {
        let json = encode(MetricResult {
            timestamps_unix_nano: vec![9007199254740993, u64::MAX],
            groups: vec![MetricGroup {
                labels: Vec::new(),
                values: vec![Some(1.5), None, Some(f64::NAN)],
            }],
        });
        assert_eq!(
            json["timestamps_unix_nano"],
            serde_json::json!(["9007199254740993", "18446744073709551615"])
        );
        assert_eq!(
            json["groups"][0]["values"],
            serde_json::json!([1.5, null, null])
        );
    }

    #[test]
    fn encodes_labels_through_any_json() {
        let json = encode(MetricResult {
            timestamps_unix_nano: vec![1],
            groups: vec![MetricGroup {
                labels: vec![
                    ("bytes".into(), Some(AnyValue::Bytes(vec![0xab, 0x01]))),
                    (
                        "array".into(),
                        Some(AnyValue::Array(vec![
                            AnyValue::Int(1),
                            AnyValue::String("x".into()),
                        ])),
                    ),
                    ("absent".into(), None),
                    ("int".into(), Some(AnyValue::Int(5))),
                ],
                values: vec![Some(1.0)],
            }],
        });
        assert_eq!(
            json["groups"][0]["labels"],
            serde_json::json!({"bytes": "ab01", "array": [1, "x"], "absent": null, "int": 5})
        );
    }

    #[test]
    fn encodes_names() {
        let json: Value = serde_json::from_slice(&encode_names(MetricNames {
            metrics: vec![MetricName {
                name: "a".into(),
                kind: MetricNameKind::UpDownCounter,
                unit: "By".into(),
                series: 4,
            }],
            truncated: true,
        }))
        .unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "metrics": [{"name": "a", "kind": "updowncounter", "unit": "By", "series": 4}],
                "truncated": true
            })
        );
    }
}
