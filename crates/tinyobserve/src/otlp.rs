use std::fmt;
use std::io::Read;
use std::sync::Arc;

use flate2::read::GzDecoder;
use prost::Message;

use tinyobserve_telemetry as telemetry;

pub const MAX_BODY_BYTES: usize = 4 << 20;
pub const MAX_DECODED_BYTES: usize = 8 << 20;
pub const MAX_ITEMS: usize = 200_000;
// About 360 bytes per record across prost and storage structs: 50k records ~ 18 MiB, x4 in flight.
pub const MAX_RECORDS: usize = 50_000;
// 4 requests in flight x 16 MiB = 64 MiB worst case.
pub const MAX_EXPANDED_BYTES: usize = 16 << 20;
const MAX_DEPTH: usize = 100;

#[derive(Clone, PartialEq, Message)]
pub struct ExportLogsServiceRequest {
    #[prost(message, repeated, tag = "1")]
    pub resource_logs: Vec<ResourceLogs>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ResourceLogs {
    #[prost(message, optional, tag = "1")]
    pub resource: Option<Resource>,
    #[prost(message, repeated, tag = "2")]
    pub scope_logs: Vec<ScopeLogs>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Resource {
    #[prost(message, repeated, tag = "1")]
    pub attributes: Vec<KeyValue>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ScopeLogs {
    #[prost(message, optional, tag = "1")]
    pub scope: Option<InstrumentationScope>,
    #[prost(message, repeated, tag = "2")]
    pub log_records: Vec<LogRecord>,
}

#[derive(Clone, PartialEq, Message)]
pub struct InstrumentationScope {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub version: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct LogRecord {
    #[prost(fixed64, tag = "1")]
    pub time_unix_nano: u64,
    #[prost(int32, tag = "2")]
    pub severity_number: i32,
    #[prost(string, tag = "3")]
    pub severity_text: String,
    #[prost(message, optional, tag = "5")]
    pub body: Option<AnyValue>,
    #[prost(message, repeated, tag = "6")]
    pub attributes: Vec<KeyValue>,
    #[prost(fixed32, tag = "8")]
    pub flags: u32,
    #[prost(bytes = "vec", tag = "9")]
    pub trace_id: Vec<u8>,
    #[prost(bytes = "vec", tag = "10")]
    pub span_id: Vec<u8>,
    #[prost(fixed64, tag = "11")]
    pub observed_time_unix_nano: u64,
}

#[derive(Clone, PartialEq, Message)]
pub struct KeyValue {
    #[prost(string, tag = "1")]
    pub key: String,
    #[prost(message, optional, tag = "2")]
    pub value: Option<AnyValue>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AnyValue {
    #[prost(oneof = "any_value::Value", tags = "1, 2, 3, 4, 5, 6, 7")]
    pub value: Option<any_value::Value>,
}

pub mod any_value {
    use prost::Oneof;

    #[derive(Clone, PartialEq, Oneof)]
    pub enum Value {
        #[prost(string, tag = "1")]
        StringValue(String),
        #[prost(bool, tag = "2")]
        BoolValue(bool),
        #[prost(int64, tag = "3")]
        IntValue(i64),
        #[prost(double, tag = "4")]
        DoubleValue(f64),
        #[prost(message, tag = "5")]
        ArrayValue(super::ArrayValue),
        #[prost(message, tag = "6")]
        KvlistValue(super::KeyValueList),
        #[prost(bytes = "vec", tag = "7")]
        BytesValue(Vec<u8>),
    }
}

#[derive(Clone, PartialEq, Message)]
pub struct ArrayValue {
    #[prost(message, repeated, tag = "1")]
    pub values: Vec<AnyValue>,
}

#[derive(Clone, PartialEq, Message)]
pub struct KeyValueList {
    #[prost(message, repeated, tag = "1")]
    pub values: Vec<KeyValue>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Status {
    #[prost(int32, tag = "1")]
    pub code: i32,
    #[prost(string, tag = "2")]
    pub message: String,
}

#[derive(Debug)]
pub enum DecodeError {
    TooLarge,
    Malformed(String),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::TooLarge => write!(f, "payload too large"),
            DecodeError::Malformed(reason) => write!(f, "malformed payload: {reason}"),
        }
    }
}

impl std::error::Error for DecodeError {}

pub fn decode(body: &[u8], gzip: bool) -> Result<ExportLogsServiceRequest, DecodeError> {
    let inflated;
    let raw = if gzip {
        let mut buf = Vec::new();
        GzDecoder::new(body)
            .take(MAX_DECODED_BYTES as u64 + 1)
            .read_to_end(&mut buf)
            .map_err(|err| DecodeError::Malformed(err.to_string()))?;
        inflated = buf;
        &inflated[..]
    } else {
        body
    };
    if raw.len() > MAX_DECODED_BYTES {
        return Err(DecodeError::TooLarge);
    }
    count_items(raw, Kind::Request, 0, &mut Counts::default())?;
    ExportLogsServiceRequest::decode(raw).map_err(|err| DecodeError::Malformed(err.to_string()))
}

#[derive(Clone, Copy)]
enum Kind {
    Request,
    ResourceLogs,
    Resource,
    ScopeLogs,
    LogRecord,
    KeyValue,
    AnyValue,
    ArrayValue,
    KeyValueList,
}

fn child(parent: Kind, field: u64) -> Option<Kind> {
    use Kind::*;
    Some(match (parent, field) {
        (Request, 1) => ResourceLogs,
        (ResourceLogs, 1) => Resource,
        (ResourceLogs, 2) => ScopeLogs,
        (ScopeLogs, 2) => LogRecord,
        (Resource, 1) | (LogRecord, 6) | (KeyValueList, 1) => KeyValue,
        (LogRecord, 5) | (KeyValue, 2) | (ArrayValue, 1) => AnyValue,
        (AnyValue, 5) => ArrayValue,
        (AnyValue, 6) => KeyValueList,
        _ => return None,
    })
}

fn varint(buf: &mut &[u8]) -> Result<u64, DecodeError> {
    prost::encoding::decode_varint(buf).map_err(|err| DecodeError::Malformed(err.to_string()))
}

#[derive(Default)]
struct Counts {
    items: usize,
    records: usize,
}

// Walks the wire format without allocating, so tiny nested messages cannot make prost over-allocate.
fn count_items(
    mut buf: &[u8],
    kind: Kind,
    depth: usize,
    counts: &mut Counts,
) -> Result<(), DecodeError> {
    let malformed = |reason: &str| DecodeError::Malformed(reason.to_owned());
    if depth > MAX_DEPTH {
        return Err(malformed("nesting too deep"));
    }
    while !buf.is_empty() {
        let tag = varint(&mut buf)?;
        let skip = match tag & 7 {
            0 => {
                varint(&mut buf)?;
                0
            }
            1 => 8,
            5 => 4,
            2 => {
                let len = varint(&mut buf)?;
                let len = usize::try_from(len).map_err(|_| malformed("length overflow"))?;
                if len > buf.len() {
                    return Err(malformed("truncated message"));
                }
                let (payload, rest) = buf.split_at(len);
                buf = rest;
                if let Some(next) = child(kind, tag >> 3) {
                    counts.items += 1;
                    counts.records += usize::from(matches!(next, Kind::LogRecord));
                    if counts.items > MAX_ITEMS || counts.records > MAX_RECORDS {
                        return Err(DecodeError::TooLarge);
                    }
                    count_items(payload, next, depth + 1, counts)?;
                }
                0
            }
            _ => return Err(malformed("unsupported wire type")),
        };
        if skip > buf.len() {
            return Err(malformed("truncated field"));
        }
        buf = &buf[skip..];
    }
    Ok(())
}

pub fn into_records(
    req: ExportLogsServiceRequest,
    received_unix_nano: u64,
) -> Result<Vec<telemetry::LogRecord>, DecodeError> {
    let mut out = Vec::new();
    let mut expanded = 0usize;
    for resource_logs in req.resource_logs {
        let resource = resource_logs.resource.unwrap_or_default();
        let resource_len = resource.encoded_len();
        let resource: Arc<[telemetry::KeyValue]> =
            resource.attributes.into_iter().map(key_value).collect();
        for scope_logs in resource_logs.scope_logs {
            let scope = scope_logs.scope.unwrap_or_default();
            let per_record = resource_len + scope.name.len() + scope.version.len();
            let scope_name: Arc<str> = Arc::from(scope.name);
            let scope_version: Arc<str> = Arc::from(scope.version);
            expanded =
                expanded.saturating_add(per_record.saturating_mul(scope_logs.log_records.len()));
            if expanded > MAX_EXPANDED_BYTES {
                return Err(DecodeError::TooLarge);
            }
            for record in scope_logs.log_records {
                let time = [record.time_unix_nano, record.observed_time_unix_nano]
                    .into_iter()
                    .find(|time| *time != 0)
                    .unwrap_or(received_unix_nano);
                if time > i64::MAX as u64 {
                    return Err(DecodeError::Malformed("timestamp out of range".into()));
                }
                out.push(telemetry::LogRecord {
                    time_unix_nano: time,
                    observed_time_unix_nano: record.observed_time_unix_nano,
                    severity_number: record.severity_number,
                    severity_text: record.severity_text,
                    body: record.body.map(any_value),
                    attributes: record.attributes.into_iter().map(key_value).collect(),
                    resource_attributes: Arc::clone(&resource),
                    scope_name: Arc::clone(&scope_name),
                    scope_version: Arc::clone(&scope_version),
                    trace_id: record.trace_id,
                    span_id: record.span_id,
                    flags: record.flags,
                });
            }
        }
    }
    Ok(out)
}

fn any_value(value: AnyValue) -> telemetry::AnyValue {
    use any_value::Value;
    match value.value {
        None => telemetry::AnyValue::Empty,
        Some(Value::StringValue(v)) => telemetry::AnyValue::String(v),
        Some(Value::BoolValue(v)) => telemetry::AnyValue::Bool(v),
        Some(Value::IntValue(v)) => telemetry::AnyValue::Int(v),
        Some(Value::DoubleValue(v)) => telemetry::AnyValue::Double(v),
        Some(Value::ArrayValue(v)) => {
            telemetry::AnyValue::Array(v.values.into_iter().map(any_value).collect())
        }
        Some(Value::KvlistValue(v)) => {
            telemetry::AnyValue::KeyValueList(v.values.into_iter().map(key_value).collect())
        }
        Some(Value::BytesValue(v)) => telemetry::AnyValue::Bytes(v),
    }
}

fn key_value(kv: KeyValue) -> telemetry::KeyValue {
    telemetry::KeyValue {
        key: kv.key,
        value: kv.value.map(any_value),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::Compression;
    use flate2::write::GzEncoder;

    use super::any_value::Value;
    use super::*;

    fn ld(tag: u8, payload: &[u8]) -> Vec<u8> {
        assert!(payload.len() < 128);
        let mut out = vec![tag, payload.len() as u8];
        out.extend_from_slice(payload);
        out
    }

    fn gz(data: &[u8]) -> Vec<u8> {
        let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    fn av(value: Value) -> AnyValue {
        AnyValue { value: Some(value) }
    }

    fn kv(key: &str, value: Value) -> KeyValue {
        KeyValue {
            key: key.into(),
            value: Some(av(value)),
        }
    }

    #[test]
    fn decodes_every_log_record_field() {
        let attr = [ld(0x0A, b"k"), ld(0x12, &ld(0x0A, b"v"))].concat();
        let record = [
            vec![0x09],
            1u64.to_le_bytes().to_vec(),
            vec![0x10, 9],
            ld(0x1A, b"INFO"),
            ld(0x2A, &ld(0x0A, b"hi")),
            ld(0x32, &attr),
            vec![0x45],
            7u32.to_le_bytes().to_vec(),
            ld(0x4A, &[0xAA; 16]),
            ld(0x52, &[0xBB; 8]),
            vec![0x59],
            2u64.to_le_bytes().to_vec(),
        ]
        .concat();
        let scope = [
            ld(0x0A, &[ld(0x0A, b"lib"), ld(0x12, b"1.0")].concat()),
            ld(0x12, &record),
        ]
        .concat();
        let res_attr = [ld(0x0A, b"service.name"), ld(0x12, &ld(0x0A, b"svc"))].concat();
        let resource_logs = [ld(0x0A, &ld(0x0A, &res_attr)), ld(0x12, &scope)].concat();
        let wire = ld(0x0A, &resource_logs);

        let req = decode(&wire, false).unwrap();
        let rl = &req.resource_logs[0];
        assert_eq!(
            rl.resource.as_ref().unwrap().attributes,
            vec![kv("service.name", Value::StringValue("svc".into()))]
        );
        let scope = rl.scope_logs[0].scope.as_ref().unwrap();
        assert_eq!(
            (scope.name.as_str(), scope.version.as_str()),
            ("lib", "1.0")
        );
        let rec = &rl.scope_logs[0].log_records[0];
        assert_eq!(rec.time_unix_nano, 1);
        assert_eq!(rec.severity_number, 9);
        assert_eq!(rec.severity_text, "INFO");
        assert_eq!(rec.body, Some(av(Value::StringValue("hi".into()))));
        assert_eq!(
            rec.attributes,
            vec![kv("k", Value::StringValue("v".into()))]
        );
        assert_eq!(rec.flags, 7);
        assert_eq!(rec.trace_id, vec![0xAA; 16]);
        assert_eq!(rec.span_id, vec![0xBB; 8]);
        assert_eq!(rec.observed_time_unix_nano, 2);
    }

    #[test]
    fn any_value_variants_round_trip() {
        let kvlist = KeyValueList {
            values: vec![kv("a", Value::IntValue(-1))],
        };
        let array_with_kvlist = ArrayValue {
            values: vec![av(Value::KvlistValue(kvlist))],
        };
        let kvlist_with_array = KeyValueList {
            values: vec![kv(
                "arr",
                Value::ArrayValue(ArrayValue {
                    values: vec![av(Value::BoolValue(true))],
                }),
            )],
        };
        let values = [
            Value::StringValue("s".into()),
            Value::BoolValue(true),
            Value::IntValue(i64::MIN),
            Value::DoubleValue(1.5),
            Value::ArrayValue(array_with_kvlist),
            Value::KvlistValue(kvlist_with_array),
            Value::BytesValue(vec![0, 1, 255]),
        ];
        for value in values {
            let original = av(value);
            let wire = original.encode_to_vec();
            assert_eq!(AnyValue::decode(wire.as_slice()).unwrap(), original);
        }
    }

    #[test]
    fn gzip_round_trip() {
        let req = ExportLogsServiceRequest {
            resource_logs: vec![ResourceLogs {
                resource: None,
                scope_logs: vec![],
            }],
        };
        assert_eq!(decode(&gz(&req.encode_to_vec()), true).unwrap(), req);
    }

    #[test]
    fn garbage_is_malformed() {
        let err = decode(&[0xFF, 0xFF, 0xFF], false).unwrap_err();
        assert!(matches!(err, DecodeError::Malformed(_)));
    }

    #[test]
    fn invalid_gzip_is_malformed() {
        let err = decode(b"not gzip", true).unwrap_err();
        assert!(matches!(err, DecodeError::Malformed(_)));
    }

    #[test]
    fn gzip_inflating_past_the_limit_is_too_large() {
        let over = gz(&vec![0u8; MAX_DECODED_BYTES + 1]);
        assert!(matches!(decode(&over, true), Err(DecodeError::TooLarge)));
        let exact = gz(&vec![0u8; MAX_DECODED_BYTES]);
        assert!(!matches!(decode(&exact, true), Err(DecodeError::TooLarge)));
    }

    #[test]
    fn plain_body_past_the_limit_is_too_large() {
        let over = vec![0u8; MAX_DECODED_BYTES + 1];
        assert!(matches!(decode(&over, false), Err(DecodeError::TooLarge)));
    }

    #[test]
    fn empty_input_is_an_empty_request() {
        assert!(decode(&[], false).unwrap().resource_logs.is_empty());
    }

    fn ld_long(tag: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        prost::encoding::encode_varint(payload.len() as u64, &mut out);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn copying_scope_data_into_every_record_is_bounded() {
        let req = request(vec![ResourceLogs {
            resource: None,
            scope_logs: vec![ScopeLogs {
                scope: Some(InstrumentationScope {
                    name: "x".repeat(1 << 20),
                    version: String::new(),
                }),
                log_records: vec![LogRecord::default(); 100],
            }],
        }]);
        assert!(matches!(into_records(req, 1), Err(DecodeError::TooLarge)));
    }

    #[test]
    fn too_many_resource_logs_is_too_large() {
        let wire = [0x0A, 0x00].repeat(MAX_ITEMS + 50_000);
        assert!(matches!(decode(&wire, false), Err(DecodeError::TooLarge)));
    }

    #[test]
    fn too_many_nested_attributes_is_too_large() {
        let record = [0x32, 0x00].repeat(MAX_ITEMS + 50_000);
        let scope_logs = ld_long(0x12, &record);
        let resource_logs = ld_long(0x12, &scope_logs);
        let wire = ld_long(0x0A, &resource_logs);
        assert!(matches!(decode(&wire, false), Err(DecodeError::TooLarge)));
    }

    fn empty_records_wire(count: usize) -> Vec<u8> {
        let scope_logs = [0x12, 0x00].repeat(count);
        ld_long(0x0A, &ld_long(0x12, &scope_logs))
    }

    #[test]
    fn too_many_log_records_is_too_large() {
        let wire = empty_records_wire(MAX_RECORDS + 1);
        assert!(matches!(decode(&wire, false), Err(DecodeError::TooLarge)));
    }

    #[test]
    fn exactly_the_record_limit_is_accepted() {
        let wire = empty_records_wire(MAX_RECORDS);
        let req = decode(&wire, false).unwrap();
        assert_eq!(
            req.resource_logs[0].scope_logs[0].log_records.len(),
            MAX_RECORDS
        );
    }

    #[test]
    fn truncated_input_is_malformed() {
        let err = decode(&[0x0A, 0x05, 0x01], false).unwrap_err();
        assert!(matches!(err, DecodeError::Malformed(_)));
    }

    fn log(time: u64, observed: u64) -> LogRecord {
        LogRecord {
            time_unix_nano: time,
            observed_time_unix_nano: observed,
            ..Default::default()
        }
    }

    fn resource_logs(service: &str, records: Vec<LogRecord>) -> ResourceLogs {
        ResourceLogs {
            resource: Some(Resource {
                attributes: vec![kv("service.name", Value::StringValue(service.into()))],
            }),
            scope_logs: vec![ScopeLogs {
                scope: Some(InstrumentationScope {
                    name: "lib".into(),
                    version: "1.0".into(),
                }),
                log_records: records,
            }],
        }
    }

    fn request(resource_logs: Vec<ResourceLogs>) -> ExportLogsServiceRequest {
        ExportLogsServiceRequest { resource_logs }
    }

    #[test]
    fn event_time_wins() {
        let req = request(vec![resource_logs("svc", vec![log(5, 6)])]);
        let records = into_records(req, 9).unwrap();
        assert_eq!(records[0].time_unix_nano, 5);
        assert_eq!(records[0].observed_time_unix_nano, 6);
        assert_eq!(&*records[0].scope_name, "lib");
        assert_eq!(&*records[0].scope_version, "1.0");
    }

    #[test]
    fn observed_time_is_the_fallback() {
        let req = request(vec![resource_logs("svc", vec![log(0, 6)])]);
        assert_eq!(into_records(req, 9).unwrap()[0].time_unix_nano, 6);
    }

    #[test]
    fn received_time_is_the_last_fallback() {
        let req = request(vec![resource_logs("svc", vec![log(0, 0)])]);
        let records = into_records(req, 9).unwrap();
        assert_eq!(records[0].time_unix_nano, 9);
        assert_eq!(records[0].observed_time_unix_nano, 0);
    }

    #[test]
    fn every_record_carries_its_resource() {
        let req = request(vec![
            resource_logs("a", vec![log(1, 0), log(2, 0)]),
            resource_logs("b", vec![log(3, 0)]),
        ]);
        let records = into_records(req, 9).unwrap();
        let services: Vec<_> = records
            .iter()
            .map(|r| r.resource_attributes[0].clone())
            .collect();
        let expected = |name: &str| telemetry::KeyValue {
            key: "service.name".into(),
            value: Some(telemetry::AnyValue::String(name.into())),
        };
        assert_eq!(services, [expected("a"), expected("a"), expected("b")]);
    }

    #[test]
    fn records_of_one_resource_share_the_arc() {
        let req = request(vec![
            resource_logs("a", vec![log(1, 0), log(2, 0)]),
            resource_logs("b", vec![log(3, 0)]),
        ]);
        let records = into_records(req, 9).unwrap();
        assert!(Arc::ptr_eq(
            &records[0].resource_attributes,
            &records[1].resource_attributes
        ));
        assert!(!Arc::ptr_eq(
            &records[0].resource_attributes,
            &records[2].resource_attributes
        ));
    }

    #[test]
    fn records_of_one_scope_share_the_scope_strings() {
        let req = request(vec![resource_logs("a", vec![log(1, 0), log(2, 0)])]);
        let records = into_records(req, 9).unwrap();
        assert!(Arc::ptr_eq(&records[0].scope_name, &records[1].scope_name));
        assert!(Arc::ptr_eq(
            &records[0].scope_version,
            &records[1].scope_version
        ));
    }

    #[test]
    fn empty_values_survive_translation() {
        let empty = || AnyValue { value: None };
        let record = LogRecord {
            time_unix_nano: 1,
            body: Some(empty()),
            attributes: vec![
                KeyValue {
                    key: "absent".into(),
                    value: None,
                },
                KeyValue {
                    key: "empty".into(),
                    value: Some(empty()),
                },
                kv(
                    "array",
                    Value::ArrayValue(ArrayValue {
                        values: vec![empty(), av(Value::BoolValue(true))],
                    }),
                ),
            ],
            ..Default::default()
        };
        let req = request(vec![resource_logs("svc", vec![record])]);
        let found = into_records(req, 9).unwrap().remove(0);

        assert_eq!(found.body, Some(telemetry::AnyValue::Empty));
        assert_eq!(
            found.attributes,
            [
                telemetry::KeyValue {
                    key: "absent".into(),
                    value: None
                },
                telemetry::KeyValue {
                    key: "empty".into(),
                    value: Some(telemetry::AnyValue::Empty)
                },
                telemetry::KeyValue {
                    key: "array".into(),
                    value: Some(telemetry::AnyValue::Array(vec![
                        telemetry::AnyValue::Empty,
                        telemetry::AnyValue::Bool(true)
                    ]))
                },
            ]
        );
    }

    #[test]
    fn timestamp_above_i64_max_is_rejected() {
        let req = request(vec![resource_logs(
            "svc",
            vec![log(i64::MAX as u64 + 1, 0)],
        )]);
        assert!(matches!(
            into_records(req, 9),
            Err(DecodeError::Malformed(_))
        ));
    }
}
