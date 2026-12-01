use std::fmt::Write;

use serde::Deserialize;
use serde_json::{Map, Number, Value};

use tinyobserve_telemetry::{AnyValue, Cursor, KeyValue, LogRecord, Page, Query};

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

/// Lists the Monitors with their Alert states: Ok is the JSON body, Err a message to log.
pub trait Alerts: Send + Sync + 'static {
    fn list(&self) -> impl Future<Output = Result<Vec<u8>, String>> + Send;
}

pub const MAX_BODY_BYTES: usize = 64 << 10;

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

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Severity {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Fatal,
}

impl Severity {
    fn number(&self) -> i32 {
        match self {
            Self::Trace => 1,
            Self::Debug => 5,
            Self::Info => 9,
            Self::Warn => 13,
            Self::Error => 17,
            Self::Fatal => 21,
        }
    }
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
        min_severity_number: request.min_severity.as_ref().map(Severity::number),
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

fn encode_page(page: Page) -> Vec<u8> {
    let logs: Vec<Value> = page.records.iter().map(log_json).collect();
    let next_cursor = page
        .next
        .map(|cursor| format!("{}.{}", cursor.time_unix_nano, cursor.sequence));
    serde_json::to_vec(&serde_json::json!({ "logs": logs, "next_cursor": next_cursor }))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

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

    fn encode(records: Vec<LogRecord>, next: Option<Cursor>) -> Value {
        let cursors = records
            .iter()
            .zip(0..)
            .map(|(r, sequence)| Cursor {
                time_unix_nano: r.time_unix_nano,
                sequence,
            })
            .collect();
        serde_json::from_slice(&encode_page(Page {
            records,
            cursors,
            next,
        }))
        .unwrap()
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

    #[test]
    fn encodes_every_value_kind() {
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
        let json = encode(vec![log], None);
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
    fn next_cursor_is_time_dot_sequence() {
        let next = Cursor {
            time_unix_nano: 12,
            sequence: 4,
        };
        assert_eq!(encode(Vec::new(), Some(next))["next_cursor"], "12.4");
    }
}
