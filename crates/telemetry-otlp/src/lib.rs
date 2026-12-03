use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::io::Read;
use std::sync::Arc;

use flate2::read::GzDecoder;
use prost::Message;

use tinyobserve_telemetry as telemetry;

mod config;
mod server;

pub use config::{Config, ConfigError};
pub use server::serve;

pub const MAX_BODY_BYTES: usize = 4 << 20;
pub const MAX_DECODED_BYTES: usize = 8 << 20;
pub const MAX_ITEMS: usize = 200_000;
// About 360 bytes per record across prost and storage structs: 50k records ~ 18 MiB, x4 in flight.
pub const MAX_RECORDS: usize = 50_000;
// Same cap as records.
pub const MAX_POINTS: usize = 50_000;
// 4 requests in flight x 16 MiB = 64 MiB worst case.
pub const MAX_EXPANDED_BYTES: usize = 16 << 20;
// A span is about twice a log record in memory, so this holds the same memory as 50,000 records.
pub const MAX_SPANS: usize = 25_000;
// Caps the distinct set-aside metrics listed per request.
pub const MAX_NAMED_SET_ASIDE: usize = 1024;
const MAX_NAME_BYTES: usize = 128;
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

#[derive(Clone, PartialEq, Eq, Message)]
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
pub struct ExportMetricsServiceRequest {
    #[prost(message, repeated, tag = "1")]
    pub resource_metrics: Vec<ResourceMetrics>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ResourceMetrics {
    #[prost(message, optional, tag = "1")]
    pub resource: Option<Resource>,
    #[prost(message, repeated, tag = "2")]
    pub scope_metrics: Vec<ScopeMetrics>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ScopeMetrics {
    #[prost(message, optional, tag = "1")]
    pub scope: Option<InstrumentationScope>,
    #[prost(message, repeated, tag = "2")]
    pub metrics: Vec<Metric>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Metric {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "3")]
    pub unit: String,
    #[prost(oneof = "metric::Data", tags = "5, 7, 9, 10, 11")]
    pub data: Option<metric::Data>,
}

pub mod metric {
    use prost::Oneof;

    #[derive(Clone, PartialEq, Oneof)]
    pub enum Data {
        #[prost(message, tag = "5")]
        Gauge(super::Gauge),
        #[prost(message, tag = "7")]
        Sum(super::Sum),
        #[prost(message, tag = "9")]
        Histogram(super::Histogram),
        #[prost(message, tag = "10")]
        ExponentialHistogram(super::SetAside),
        #[prost(message, tag = "11")]
        Summary(super::Summary),
    }
}

#[derive(Clone, PartialEq, Message)]
pub struct Gauge {
    #[prost(message, repeated, tag = "1")]
    pub data_points: Vec<NumberDataPoint>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Sum {
    #[prost(message, repeated, tag = "1")]
    pub data_points: Vec<NumberDataPoint>,
    #[prost(int32, tag = "2")]
    pub aggregation_temporality: i32,
    #[prost(bool, tag = "3")]
    pub is_monotonic: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct Histogram {
    #[prost(message, repeated, tag = "1")]
    pub data_points: Vec<HistogramDataPoint>,
    #[prost(int32, tag = "2")]
    pub aggregation_temporality: i32,
}

// Exponential histograms are only counted, so their points decode to nothing.
#[derive(Clone, PartialEq, Eq, Message)]
pub struct SetAside {
    #[prost(message, repeated, tag = "1")]
    pub data_points: Vec<Empty>,
}

#[derive(Clone, PartialEq, Eq, Message)]
pub struct Empty {}

#[derive(Clone, PartialEq, Message)]
pub struct Summary {
    #[prost(message, repeated, tag = "1")]
    pub data_points: Vec<SummaryDataPoint>,
}

#[derive(Clone, PartialEq, Message)]
pub struct SummaryDataPoint {
    #[prost(fixed64, tag = "2")]
    pub start_time_unix_nano: u64,
    #[prost(fixed64, tag = "3")]
    pub time_unix_nano: u64,
    #[prost(fixed64, tag = "4")]
    pub count: u64,
    #[prost(double, tag = "5")]
    pub sum: f64,
    #[prost(message, repeated, tag = "6")]
    pub quantile_values: Vec<ValueAtQuantile>,
    #[prost(message, repeated, tag = "7")]
    pub attributes: Vec<KeyValue>,
    #[prost(uint32, tag = "8")]
    pub flags: u32,
}

#[derive(Clone, PartialEq, Message)]
pub struct ValueAtQuantile {
    #[prost(double, tag = "1")]
    pub quantile: f64,
    #[prost(double, tag = "2")]
    pub value: f64,
}

#[derive(Clone, PartialEq, Message)]
pub struct NumberDataPoint {
    #[prost(fixed64, tag = "2")]
    pub start_time_unix_nano: u64,
    #[prost(fixed64, tag = "3")]
    pub time_unix_nano: u64,
    #[prost(oneof = "number_data_point::Value", tags = "4, 6")]
    pub value: Option<number_data_point::Value>,
    #[prost(message, repeated, tag = "7")]
    pub attributes: Vec<KeyValue>,
    #[prost(uint32, tag = "8")]
    pub flags: u32,
}

pub mod number_data_point {
    use prost::Oneof;

    #[derive(Clone, PartialEq, Oneof)]
    pub enum Value {
        #[prost(double, tag = "4")]
        AsDouble(f64),
        #[prost(sfixed64, tag = "6")]
        AsInt(i64),
    }
}

#[derive(Clone, PartialEq, Message)]
pub struct HistogramDataPoint {
    #[prost(fixed64, tag = "2")]
    pub start_time_unix_nano: u64,
    #[prost(fixed64, tag = "3")]
    pub time_unix_nano: u64,
    #[prost(fixed64, tag = "4")]
    pub count: u64,
    #[prost(double, optional, tag = "5")]
    pub sum: Option<f64>,
    #[prost(fixed64, repeated, tag = "6")]
    pub bucket_counts: Vec<u64>,
    #[prost(double, repeated, tag = "7")]
    pub explicit_bounds: Vec<f64>,
    #[prost(message, repeated, tag = "9")]
    pub attributes: Vec<KeyValue>,
    #[prost(uint32, tag = "10")]
    pub flags: u32,
    #[prost(double, optional, tag = "11")]
    pub min: Option<f64>,
    #[prost(double, optional, tag = "12")]
    pub max: Option<f64>,
}

#[derive(Clone, PartialEq, Eq, Message)]
pub struct ExportMetricsServiceResponse {
    #[prost(message, optional, tag = "1")]
    pub partial_success: Option<ExportMetricsPartialSuccess>,
}

#[derive(Clone, PartialEq, Eq, Message)]
pub struct ExportMetricsPartialSuccess {
    #[prost(int64, tag = "1")]
    pub rejected_data_points: i64,
    #[prost(string, tag = "2")]
    pub error_message: String,
}

#[derive(Clone, PartialEq, Eq, Message)]
pub struct ExportLogsServiceResponse {
    #[prost(message, optional, tag = "1")]
    pub partial_success: Option<ExportLogsPartialSuccess>,
}

#[derive(Clone, PartialEq, Eq, Message)]
pub struct ExportLogsPartialSuccess {
    #[prost(int64, tag = "1")]
    pub rejected_log_records: i64,
    #[prost(string, tag = "2")]
    pub error_message: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct ExportTraceServiceRequest {
    #[prost(message, repeated, tag = "1")]
    pub resource_spans: Vec<ResourceSpans>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ResourceSpans {
    #[prost(message, optional, tag = "1")]
    pub resource: Option<Resource>,
    #[prost(message, repeated, tag = "2")]
    pub scope_spans: Vec<ScopeSpans>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ScopeSpans {
    #[prost(message, optional, tag = "1")]
    pub scope: Option<InstrumentationScope>,
    #[prost(message, repeated, tag = "2")]
    pub spans: Vec<Span>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Span {
    #[prost(bytes = "vec", tag = "1")]
    pub trace_id: Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    pub span_id: Vec<u8>,
    #[prost(string, tag = "3")]
    pub trace_state: String,
    #[prost(bytes = "vec", tag = "4")]
    pub parent_span_id: Vec<u8>,
    #[prost(string, tag = "5")]
    pub name: String,
    #[prost(int32, tag = "6")]
    pub kind: i32,
    #[prost(fixed64, tag = "7")]
    pub start_time_unix_nano: u64,
    #[prost(fixed64, tag = "8")]
    pub end_time_unix_nano: u64,
    #[prost(message, repeated, tag = "9")]
    pub attributes: Vec<KeyValue>,
    #[prost(message, repeated, tag = "11")]
    pub events: Vec<SpanEvent>,
    #[prost(message, repeated, tag = "13")]
    pub links: Vec<SpanLink>,
    #[prost(message, optional, tag = "15")]
    pub status: Option<SpanStatus>,
    #[prost(fixed32, tag = "16")]
    pub flags: u32,
}

#[derive(Clone, PartialEq, Message)]
pub struct SpanEvent {
    #[prost(fixed64, tag = "1")]
    pub time_unix_nano: u64,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(message, repeated, tag = "3")]
    pub attributes: Vec<KeyValue>,
}

#[derive(Clone, PartialEq, Message)]
pub struct SpanLink {
    #[prost(bytes = "vec", tag = "1")]
    pub trace_id: Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    pub span_id: Vec<u8>,
    #[prost(string, tag = "3")]
    pub trace_state: String,
    #[prost(message, repeated, tag = "4")]
    pub attributes: Vec<KeyValue>,
    #[prost(fixed32, tag = "6")]
    pub flags: u32,
}

#[derive(Clone, PartialEq, Eq, Message)]
pub struct SpanStatus {
    #[prost(string, tag = "2")]
    pub message: String,
    #[prost(int32, tag = "3")]
    pub code: i32,
}

#[derive(Clone, PartialEq, Eq, Message)]
pub struct ExportTraceServiceResponse {
    #[prost(message, optional, tag = "1")]
    pub partial_success: Option<ExportTracePartialSuccess>,
}

#[derive(Clone, PartialEq, Eq, Message)]
pub struct ExportTracePartialSuccess {
    #[prost(int64, tag = "1")]
    pub rejected_spans: i64,
    #[prost(string, tag = "2")]
    pub error_message: String,
}

#[derive(Clone, PartialEq, Eq, Message)]
pub struct Status {
    #[prost(int32, tag = "1")]
    pub code: i32,
    #[prost(string, tag = "2")]
    pub message: String,
}

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("payload too large")]
    TooLarge,
    #[error("malformed payload: {0}")]
    Inflate(#[from] std::io::Error),
    #[error("malformed payload: {0}")]
    Protobuf(#[from] prost::DecodeError),
    #[error("malformed payload: {0}")]
    Malformed(&'static str),
}

pub fn decode(body: &[u8], gzip: bool) -> Result<ExportLogsServiceRequest, DecodeError> {
    decode_with(body, gzip, Kind::Request, MAX_RECORDS)
}

pub fn decode_metrics(body: &[u8], gzip: bool) -> Result<ExportMetricsServiceRequest, DecodeError> {
    decode_with(body, gzip, Kind::MetricsRequest, MAX_POINTS)
}

pub fn decode_traces(body: &[u8], gzip: bool) -> Result<ExportTraceServiceRequest, DecodeError> {
    decode_with(body, gzip, Kind::TracesRequest, MAX_SPANS)
}

fn decode_with<T: Message + Default>(
    body: &[u8],
    gzip: bool,
    root: Kind,
    max_records: usize,
) -> Result<T, DecodeError> {
    let inflated;
    let raw = if gzip {
        let mut buf = Vec::new();
        GzDecoder::new(body)
            .take(MAX_DECODED_BYTES as u64 + 1)
            .read_to_end(&mut buf)?;
        inflated = buf;
        &inflated[..]
    } else {
        body
    };
    if raw.len() > MAX_DECODED_BYTES {
        return Err(DecodeError::TooLarge);
    }
    count_items(raw, root, 0, &mut Counts::new(max_records))?;
    Ok(T::decode(raw)?)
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
    MetricsRequest,
    ResourceMetrics,
    ScopeMetrics,
    Metric,
    NumberData,
    HistogramData,
    SetAsideData,
    SummaryData,
    NumberPoint,
    HistogramPoint,
    SetAsidePoint,
    SummaryPoint,
    QuantileValue,
    TracesRequest,
    ResourceSpans,
    ScopeSpans,
    Span,
    SpanEvent,
    SpanLink,
}

fn child(parent: Kind, field: u64) -> Option<Kind> {
    use Kind::*;
    Some(match (parent, field) {
        (Request, 1) => ResourceLogs,
        (ResourceLogs, 1) => Resource,
        (ResourceLogs, 2) => ScopeLogs,
        (ScopeLogs, 2) => LogRecord,
        (MetricsRequest, 1) => ResourceMetrics,
        (ResourceMetrics, 1) => Resource,
        (ResourceMetrics, 2) => ScopeMetrics,
        (ScopeMetrics, 2) => Metric,
        (Metric, 5 | 7) => NumberData,
        (Metric, 9) => HistogramData,
        (Metric, 10) => SetAsideData,
        (Metric, 11) => SummaryData,
        (NumberData, 1) => NumberPoint,
        (HistogramData, 1) => HistogramPoint,
        (SetAsideData, 1) => SetAsidePoint,
        (SummaryData, 1) => SummaryPoint,
        (SummaryPoint, 6) => QuantileValue,
        (TracesRequest, 1) => ResourceSpans,
        (ResourceSpans, 1) => Resource,
        (ResourceSpans, 2) => ScopeSpans,
        (ScopeSpans, 2) => Span,
        (Span, 11) => SpanEvent,
        (Span, 13) => SpanLink,
        (Span, 9) | (SpanEvent, 3) | (SpanLink, 4) => KeyValue,
        (NumberPoint | SummaryPoint, 7) | (HistogramPoint, 9) => KeyValue,
        (Resource | KeyValueList, 1) | (LogRecord, 6) => KeyValue,
        (LogRecord, 5) | (KeyValue, 2) | (ArrayValue, 1) => AnyValue,
        (AnyValue, 5) => ArrayValue,
        (AnyValue, 6) => KeyValueList,
        _ => return None,
    })
}

fn varint(buf: &mut &[u8]) -> Result<u64, DecodeError> {
    Ok(prost::encoding::decode_varint(buf)?)
}

struct Counts {
    items: usize,
    records: usize,
    max_records: usize,
}

impl Counts {
    fn new(max_records: usize) -> Self {
        Self {
            items: 0,
            records: 0,
            max_records,
        }
    }
}

// Walks the wire format without allocating, so tiny nested messages cannot make prost over-allocate.
fn count_items(
    mut buf: &[u8],
    kind: Kind,
    depth: usize,
    counts: &mut Counts,
) -> Result<(), DecodeError> {
    let malformed = |reason: &'static str| DecodeError::Malformed(reason);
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
                    counts.records += usize::from(matches!(
                        next,
                        Kind::LogRecord
                            | Kind::NumberPoint
                            | Kind::HistogramPoint
                            | Kind::SetAsidePoint
                            | Kind::SummaryPoint
                            | Kind::Span
                    ));
                    if counts.items > MAX_ITEMS || counts.records > counts.max_records {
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
                out.push(telemetry::LogRecord {
                    time_unix_nano: record.time_unix_nano,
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

fn temporality(value: i32) -> telemetry::Temporality {
    match value {
        1 => telemetry::Temporality::Delta,
        2 => telemetry::Temporality::Cumulative,
        _ => telemetry::Temporality::Unspecified,
    }
}

fn number(value: Option<number_data_point::Value>) -> telemetry::Number {
    match value {
        Some(number_data_point::Value::AsInt(v)) => telemetry::Number::Int(v),
        Some(number_data_point::Value::AsDouble(v)) => telemetry::Number::Double(v),
        None => telemetry::Number::Double(f64::NAN),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct SetAsideMetric {
    pub service: String,
    pub name: String,
    pub kind: &'static str,
    pub points: u64,
}

fn truncated(text: &str) -> String {
    text[..text.floor_char_boundary(MAX_NAME_BYTES)].to_owned()
}

fn service_name(attributes: &[KeyValue]) -> String {
    let name = attributes.iter().find_map(|kv| match &kv.value {
        Some(AnyValue {
            value: Some(any_value::Value::StringValue(name)),
        }) if kv.key == "service.name" => Some(name.as_str()),
        _ => None,
    });
    truncated(name.unwrap_or("unknown_service"))
}

type SetAsideKey = (String, String, &'static str);

fn note_set_aside(
    named: &mut HashMap<SetAsideKey, u64>,
    service: &str,
    name: &str,
    kind: &'static str,
    points: usize,
) {
    if points == 0 {
        return;
    }
    let key = (service.to_owned(), truncated(name), kind);
    let full = named.len() >= MAX_NAMED_SET_ASIDE;
    match named.entry(key) {
        Entry::Occupied(mut entry) => *entry.get_mut() += points as u64,
        Entry::Vacant(entry) if !full => {
            entry.insert(points as u64);
        }
        Entry::Vacant(_) => {}
    }
}

/// Stored points, the count of exponential histogram points set aside,
/// and those set-aside metrics by name.
pub fn into_points(
    req: ExportMetricsServiceRequest,
) -> Result<(Vec<telemetry::Point>, u64, Vec<SetAsideMetric>), DecodeError> {
    let mut out = Vec::new();
    let mut set_aside = 0u64;
    let mut named = HashMap::new();
    let mut expanded = 0usize;
    for resource_metrics in req.resource_metrics {
        let resource = resource_metrics.resource.unwrap_or_default();
        let resource_len = resource.encoded_len();
        let service = service_name(&resource.attributes);
        let resource: Arc<[telemetry::KeyValue]> =
            resource.attributes.into_iter().map(key_value).collect();
        for metric in resource_metrics
            .scope_metrics
            .into_iter()
            .flat_map(|scope| scope.metrics)
        {
            let stored = match &metric.data {
                None => continue,
                Some(metric::Data::ExponentialHistogram(points)) => {
                    set_aside += points.data_points.len() as u64;
                    note_set_aside(
                        &mut named,
                        &service,
                        &metric.name,
                        "exponential histogram",
                        points.data_points.len(),
                    );
                    continue;
                }
                Some(metric::Data::Gauge(gauge)) => gauge.data_points.len(),
                Some(metric::Data::Sum(sum)) => sum.data_points.len(),
                Some(metric::Data::Histogram(histogram)) => histogram.data_points.len(),
                Some(metric::Data::Summary(summary)) => summary.data_points.len(),
            };
            let per_point = resource_len + metric.name.len() + metric.unit.len();
            expanded = expanded.saturating_add(per_point.saturating_mul(stored));
            if expanded > MAX_EXPANDED_BYTES {
                return Err(DecodeError::TooLarge);
            }
            let name: Arc<str> = Arc::from(metric.name);
            let unit: Arc<str> = Arc::from(metric.unit);
            let build =
                |attributes: Vec<KeyValue>, start_time_unix_nano, time_unix_nano, flags, value| {
                    telemetry::Point {
                        name: Arc::clone(&name),
                        unit: Arc::clone(&unit),
                        resource_attributes: Arc::clone(&resource),
                        attributes: attributes.into_iter().map(key_value).collect(),
                        start_time_unix_nano,
                        time_unix_nano,
                        flags,
                        value,
                    }
                };
            match metric.data {
                Some(metric::Data::Gauge(gauge)) => {
                    for point in gauge.data_points {
                        let value = telemetry::PointValue::Gauge(number(point.value));
                        out.push(build(
                            point.attributes,
                            point.start_time_unix_nano,
                            point.time_unix_nano,
                            point.flags,
                            value,
                        ));
                    }
                }
                Some(metric::Data::Sum(sum)) => {
                    for point in sum.data_points {
                        let value = telemetry::PointValue::Sum {
                            value: number(point.value),
                            monotonic: sum.is_monotonic,
                            temporality: temporality(sum.aggregation_temporality),
                        };
                        out.push(build(
                            point.attributes,
                            point.start_time_unix_nano,
                            point.time_unix_nano,
                            point.flags,
                            value,
                        ));
                    }
                }
                Some(metric::Data::Histogram(histogram)) => {
                    for point in histogram.data_points {
                        let value = telemetry::PointValue::Histogram {
                            histogram: telemetry::Histogram {
                                count: point.count,
                                sum: point.sum,
                                min: point.min,
                                max: point.max,
                                bucket_counts: point.bucket_counts,
                                explicit_bounds: point.explicit_bounds,
                            },
                            temporality: temporality(histogram.aggregation_temporality),
                        };
                        out.push(build(
                            point.attributes,
                            point.start_time_unix_nano,
                            point.time_unix_nano,
                            point.flags,
                            value,
                        ));
                    }
                }
                Some(metric::Data::Summary(summary)) => {
                    for point in summary.data_points {
                        let value = telemetry::PointValue::Summary(telemetry::Summary {
                            count: point.count,
                            sum: point.sum,
                            quantiles: point
                                .quantile_values
                                .into_iter()
                                .map(|q| (q.quantile, q.value))
                                .collect(),
                        });
                        out.push(build(
                            point.attributes,
                            point.start_time_unix_nano,
                            point.time_unix_nano,
                            point.flags,
                            value,
                        ));
                    }
                }
                _ => {}
            }
        }
    }
    let named = named
        .into_iter()
        .map(|((service, name, kind), points)| SetAsideMetric {
            service,
            name,
            kind,
            points,
        })
        .collect();
    Ok((out, set_aside, named))
}

fn valid_id(id: &[u8], len: usize) -> bool {
    id.len() == len && id.iter().any(|byte| *byte != 0)
}

/// Stored spans plus the count set aside for a missing or invalid trace or span ID.
pub fn into_spans(
    req: ExportTraceServiceRequest,
) -> Result<(Vec<telemetry::Span>, u64), DecodeError> {
    let mut out = Vec::new();
    let mut set_aside = 0u64;
    let mut expanded = 0usize;
    for resource_spans in req.resource_spans {
        let resource = resource_spans.resource.unwrap_or_default();
        let resource_len = resource.encoded_len();
        let resource: Arc<[telemetry::KeyValue]> =
            resource.attributes.into_iter().map(key_value).collect();
        for scope_spans in resource_spans.scope_spans {
            let scope = scope_spans.scope.unwrap_or_default();
            let per_span = resource_len + scope.name.len() + scope.version.len();
            let scope_name: Arc<str> = Arc::from(scope.name);
            let scope_version: Arc<str> = Arc::from(scope.version);
            expanded = expanded.saturating_add(per_span.saturating_mul(scope_spans.spans.len()));
            if expanded > MAX_EXPANDED_BYTES {
                return Err(DecodeError::TooLarge);
            }
            for span in scope_spans.spans {
                if !valid_id(&span.trace_id, 16) || !valid_id(&span.span_id, 8) {
                    set_aside += 1;
                    continue;
                }
                let status = span.status.unwrap_or_default();
                out.push(telemetry::Span {
                    trace_id: span.trace_id,
                    span_id: span.span_id,
                    parent_span_id: span.parent_span_id,
                    trace_state: span.trace_state,
                    flags: span.flags,
                    name: span.name,
                    kind: span.kind,
                    start_time_unix_nano: span.start_time_unix_nano,
                    end_time_unix_nano: span.end_time_unix_nano,
                    attributes: span.attributes.into_iter().map(key_value).collect(),
                    events: span
                        .events
                        .into_iter()
                        .map(|event| telemetry::SpanEvent {
                            time_unix_nano: event.time_unix_nano,
                            name: event.name,
                            attributes: event.attributes.into_iter().map(key_value).collect(),
                        })
                        .collect(),
                    links: span
                        .links
                        .into_iter()
                        .map(|link| telemetry::SpanLink {
                            trace_id: link.trace_id,
                            span_id: link.span_id,
                            trace_state: link.trace_state,
                            attributes: link.attributes.into_iter().map(key_value).collect(),
                            flags: link.flags,
                        })
                        .collect(),
                    status_code: status.code,
                    status_message: status.message,
                    resource_attributes: Arc::clone(&resource),
                    scope_name: Arc::clone(&scope_name),
                    scope_version: Arc::clone(&scope_version),
                });
            }
        }
    }
    Ok((out, set_aside))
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
        let mut out = vec![tag, u8::try_from(payload.len()).unwrap()];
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
        assert!(matches!(err, DecodeError::Protobuf(_)));
        assert!(err.to_string().starts_with("malformed payload: "));
        let source = std::error::Error::source(&err).unwrap();
        assert!(source.is::<prost::DecodeError>());
    }

    #[test]
    fn invalid_gzip_is_malformed() {
        let err = decode(b"not gzip", true).unwrap_err();
        assert!(matches!(err, DecodeError::Inflate(_)));
        assert!(err.to_string().starts_with("malformed payload: "));
        let source = std::error::Error::source(&err).unwrap();
        assert!(source.is::<std::io::Error>());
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
        assert!(matches!(into_records(req), Err(DecodeError::TooLarge)));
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
        assert!(err.to_string().starts_with("malformed payload: "));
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
    fn translation_keeps_times_and_scope() {
        let req = request(vec![resource_logs("svc", vec![log(5, 6)])]);
        let records = into_records(req).unwrap();
        assert_eq!(records[0].time_unix_nano, 5);
        assert_eq!(records[0].observed_time_unix_nano, 6);
        assert_eq!(&*records[0].scope_name, "lib");
        assert_eq!(&*records[0].scope_version, "1.0");
    }

    #[test]
    fn every_record_carries_its_resource() {
        let req = request(vec![
            resource_logs("a", vec![log(1, 0), log(2, 0)]),
            resource_logs("b", vec![log(3, 0)]),
        ]);
        let records = into_records(req).unwrap();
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
        let records = into_records(req).unwrap();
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
        let records = into_records(req).unwrap();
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
        let found = into_records(req).unwrap().remove(0);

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
    fn decodes_every_metric_field() {
        let attr = [ld(0x0A, b"k"), ld(0x12, &ld(0x0A, b"v"))].concat();
        let number = |value: Vec<u8>| {
            [
                vec![0x11],
                1u64.to_le_bytes().to_vec(),
                vec![0x19],
                2u64.to_le_bytes().to_vec(),
                value,
                ld(0x3A, &attr),
                vec![0x40, 5],
            ]
            .concat()
        };
        let as_double = [vec![0x21], 1.5f64.to_le_bytes().to_vec()].concat();
        let as_int = [vec![0x31], (-4i64).to_le_bytes().to_vec()].concat();
        let gauge = ld(0x0A, &number(as_double));
        let sum = [ld(0x0A, &number(as_int)), vec![0x10, 2, 0x18, 1]].concat();
        let histogram_point = [
            vec![0x11],
            1u64.to_le_bytes().to_vec(),
            vec![0x19],
            2u64.to_le_bytes().to_vec(),
            vec![0x21],
            3u64.to_le_bytes().to_vec(),
            vec![0x29],
            4.5f64.to_le_bytes().to_vec(),
            ld(0x32, &[1u64.to_le_bytes(), 2u64.to_le_bytes()].concat()),
            ld(0x3A, &0.5f64.to_le_bytes()),
            ld(0x4A, &attr),
            vec![0x50, 6],
            vec![0x59],
            0.25f64.to_le_bytes().to_vec(),
            vec![0x61],
            9.5f64.to_le_bytes().to_vec(),
        ]
        .concat();
        let histogram = [ld(0x0A, &histogram_point), vec![0x10, 1]].concat();
        let set_aside = ld(0x0A, &[]);
        let quantile = |q: f64, v: f64| {
            ld(
                0x32,
                &[
                    vec![0x09],
                    q.to_le_bytes().to_vec(),
                    vec![0x11],
                    v.to_le_bytes().to_vec(),
                ]
                .concat(),
            )
        };
        let summary_point = [
            vec![0x11],
            1u64.to_le_bytes().to_vec(),
            vec![0x19],
            2u64.to_le_bytes().to_vec(),
            vec![0x21],
            3u64.to_le_bytes().to_vec(),
            vec![0x29],
            4.5f64.to_le_bytes().to_vec(),
            quantile(0.5, 1.5),
            quantile(0.99, 2.5),
            ld(0x3A, &attr),
            vec![0x40, 7],
        ]
        .concat();
        let summary = ld(0x0A, &summary_point);
        let metrics = [
            [ld(0x0A, b"g"), ld(0x1A, b"u"), ld(0x2A, &gauge)].concat(),
            [ld(0x0A, b"s"), ld(0x3A, &sum)].concat(),
            [ld(0x0A, b"h"), ld(0x4A, &histogram)].concat(),
            ld(0x52, &set_aside),
            [ld(0x0A, b"q"), ld(0x5A, &summary)].concat(),
        ];
        let scope = metrics
            .iter()
            .map(|m| ld(0x12, m))
            .collect::<Vec<_>>()
            .concat();
        let res_attr = [ld(0x0A, b"service.name"), ld(0x12, &ld(0x0A, b"svc"))].concat();
        let resource_metrics = [ld(0x0A, &ld(0x0A, &res_attr)), ld_long(0x12, &scope)].concat();
        let wire = ld_long(0x0A, &resource_metrics);

        let req = decode_metrics(&wire, false).unwrap();
        let found = &req.resource_metrics[0];
        assert_eq!(
            found.resource.as_ref().unwrap().attributes,
            vec![kv("service.name", Value::StringValue("svc".into()))]
        );
        let found = &found.scope_metrics[0].metrics;
        let attrs = vec![kv("k", Value::StringValue("v".into()))];

        assert_eq!((found[0].name.as_str(), found[0].unit.as_str()), ("g", "u"));
        let Some(metric::Data::Gauge(gauge)) = &found[0].data else {
            panic!("not a gauge");
        };
        let point = &gauge.data_points[0];
        assert_eq!((point.start_time_unix_nano, point.time_unix_nano), (1, 2));
        assert_eq!(point.value, Some(number_data_point::Value::AsDouble(1.5)));
        assert_eq!((&point.attributes, point.flags), (&attrs, 5));

        let Some(metric::Data::Sum(sum)) = &found[1].data else {
            panic!("not a sum");
        };
        assert_eq!(
            sum.data_points[0].value,
            Some(number_data_point::Value::AsInt(-4))
        );
        assert_eq!((sum.aggregation_temporality, sum.is_monotonic), (2, true));

        let Some(metric::Data::Histogram(histogram)) = &found[2].data else {
            panic!("not a histogram");
        };
        assert_eq!(histogram.aggregation_temporality, 1);
        let point = &histogram.data_points[0];
        assert_eq!((point.start_time_unix_nano, point.time_unix_nano), (1, 2));
        assert_eq!((point.count, point.sum), (3, Some(4.5)));
        assert_eq!(point.bucket_counts, [1, 2]);
        assert_eq!(point.explicit_bounds, [0.5]);
        assert_eq!((&point.attributes, point.flags), (&attrs, 6));
        assert_eq!((point.min, point.max), (Some(0.25), Some(9.5)));

        let Some(metric::Data::ExponentialHistogram(exp)) = &found[3].data else {
            panic!("not an exponential histogram");
        };
        assert_eq!(exp.data_points.len(), 1);
        let Some(metric::Data::Summary(summary)) = &found[4].data else {
            panic!("not a summary");
        };
        let point = &summary.data_points[0];
        assert_eq!((point.start_time_unix_nano, point.time_unix_nano), (1, 2));
        assert_eq!((point.count, point.sum), (3, 4.5));
        assert_eq!(
            point.quantile_values,
            [
                ValueAtQuantile {
                    quantile: 0.5,
                    value: 1.5
                },
                ValueAtQuantile {
                    quantile: 0.99,
                    value: 2.5
                }
            ]
        );
        assert_eq!((&point.attributes, point.flags), (&attrs, 7));
    }

    fn points_wire(metrics: &[(u8, usize)]) -> Vec<u8> {
        let scope = metrics
            .iter()
            .map(|(tag, count)| ld_long(0x12, &ld_long(*tag, &[0x0A, 0x00].repeat(*count))))
            .collect::<Vec<_>>()
            .concat();
        ld_long(0x0A, &ld_long(0x12, &scope))
    }

    #[test]
    fn too_many_data_points_is_too_large() {
        let wire = points_wire(&[(0x2A, MAX_POINTS + 1)]);
        assert!(matches!(
            decode_metrics(&wire, false),
            Err(DecodeError::TooLarge)
        ));
    }

    #[test]
    fn too_many_summary_points_is_too_large() {
        let wire = points_wire(&[(0x5A, MAX_POINTS + 1)]);
        assert!(matches!(
            decode_metrics(&wire, false),
            Err(DecodeError::TooLarge)
        ));
    }

    #[test]
    fn exactly_the_point_limit_is_accepted() {
        let wire = points_wire(&[(0x4A, MAX_POINTS)]);
        let req = decode_metrics(&wire, false).unwrap();
        let metric = &req.resource_metrics[0].scope_metrics[0].metrics[0];
        let Some(metric::Data::Histogram(histogram)) = &metric.data else {
            panic!("not a histogram");
        };
        assert_eq!(histogram.data_points.len(), MAX_POINTS);
    }

    #[test]
    fn set_aside_points_count_toward_the_limit() {
        let wire = points_wire(&[(0x2A, 25_000), (0x52, 12_500), (0x5A, 12_501)]);
        assert!(matches!(
            decode_metrics(&wire, false),
            Err(DecodeError::TooLarge)
        ));
        let wire = points_wire(&[(0x2A, 25_000), (0x52, 12_500), (0x5A, 12_500)]);
        assert!(decode_metrics(&wire, false).is_ok());
    }

    #[test]
    fn too_many_metric_point_attributes_is_too_large() {
        let point = [0x3A, 0x00].repeat(MAX_ITEMS + 50_000);
        let wire = ld_long(
            0x0A,
            &ld_long(0x12, &ld_long(0x12, &ld_long(0x2A, &ld_long(0x0A, &point)))),
        );
        assert!(matches!(
            decode_metrics(&wire, false),
            Err(DecodeError::TooLarge)
        ));
    }

    fn too_large_summary_point(point: &[u8]) {
        let wire = ld_long(
            0x0A,
            &ld_long(0x12, &ld_long(0x12, &ld_long(0x5A, &ld_long(0x0A, point)))),
        );
        assert!(matches!(
            decode_metrics(&wire, false),
            Err(DecodeError::TooLarge)
        ));
    }

    #[test]
    fn too_many_summary_point_attributes_is_too_large() {
        too_large_summary_point(&[0x3A, 0x00].repeat(MAX_ITEMS + 50_000));
    }

    #[test]
    fn too_many_quantile_values_is_too_large() {
        too_large_summary_point(&[0x32, 0x00].repeat(MAX_ITEMS + 50_000));
    }

    fn number_point(time: u64, value: Option<number_data_point::Value>) -> NumberDataPoint {
        NumberDataPoint {
            start_time_unix_nano: 1,
            time_unix_nano: time,
            value,
            attributes: vec![kv("k", Value::IntValue(1))],
            flags: 3,
        }
    }

    fn metric_of(name: &str, data: Option<metric::Data>) -> Metric {
        Metric {
            name: name.into(),
            unit: "u".into(),
            data,
        }
    }

    fn resource_metrics(service: &str, metrics: Vec<Metric>) -> ResourceMetrics {
        ResourceMetrics {
            resource: Some(Resource {
                attributes: vec![kv("service.name", Value::StringValue(service.into()))],
            }),
            scope_metrics: vec![ScopeMetrics {
                scope: None,
                metrics,
            }],
        }
    }

    fn metrics_request(resource_metrics: Vec<ResourceMetrics>) -> ExportMetricsServiceRequest {
        ExportMetricsServiceRequest { resource_metrics }
    }

    #[test]
    fn gauges_translate() {
        let gauge = Gauge {
            data_points: vec![
                number_point(5, Some(number_data_point::Value::AsInt(7))),
                number_point(6, Some(number_data_point::Value::AsDouble(0.5))),
            ],
        };
        let req = metrics_request(vec![resource_metrics(
            "svc",
            vec![metric_of("g", Some(metric::Data::Gauge(gauge)))],
        )]);
        let (points, set_aside, _) = into_points(req).unwrap();
        assert_eq!(set_aside, 0);
        assert_eq!(&*points[0].name, "g");
        assert_eq!(&*points[0].unit, "u");
        assert_eq!(
            (
                points[0].start_time_unix_nano,
                points[0].time_unix_nano,
                points[0].flags
            ),
            (1, 5, 3)
        );
        assert_eq!(
            points[0].attributes,
            [telemetry::KeyValue {
                key: "k".into(),
                value: Some(telemetry::AnyValue::Int(1))
            }]
        );
        assert_eq!(
            points[0].value,
            telemetry::PointValue::Gauge(telemetry::Number::Int(7))
        );
        assert_eq!(
            points[1].value,
            telemetry::PointValue::Gauge(telemetry::Number::Double(0.5))
        );
    }

    #[test]
    fn missing_number_value_is_nan() {
        let gauge = Gauge {
            data_points: vec![number_point(5, None)],
        };
        let req = metrics_request(vec![resource_metrics(
            "svc",
            vec![metric_of("g", Some(metric::Data::Gauge(gauge)))],
        )]);
        let (points, _, _) = into_points(req).unwrap();
        assert!(matches!(
            points[0].value,
            telemetry::PointValue::Gauge(telemetry::Number::Double(v)) if v.is_nan()
        ));
    }

    #[test]
    fn sums_keep_monotonic_and_temporality() {
        let sum = |monotonic, temporality| {
            Some(metric::Data::Sum(Sum {
                data_points: vec![number_point(5, Some(number_data_point::Value::AsInt(1)))],
                aggregation_temporality: temporality,
                is_monotonic: monotonic,
            }))
        };
        let req = metrics_request(vec![resource_metrics(
            "svc",
            vec![
                metric_of("a", sum(true, 2)),
                metric_of("b", sum(false, 1)),
                metric_of("c", sum(false, 0)),
            ],
        )]);
        let (points, _, _) = into_points(req).unwrap();
        let expected = |monotonic, temporality| telemetry::PointValue::Sum {
            value: telemetry::Number::Int(1),
            monotonic,
            temporality,
        };
        assert_eq!(
            points[0].value,
            expected(true, telemetry::Temporality::Cumulative)
        );
        assert_eq!(
            points[1].value,
            expected(false, telemetry::Temporality::Delta)
        );
        assert_eq!(
            points[2].value,
            expected(false, telemetry::Temporality::Unspecified)
        );
    }

    #[test]
    fn histograms_translate_with_and_without_optional_fields() {
        let point = |sum, min, max| HistogramDataPoint {
            time_unix_nano: 5,
            count: 3,
            sum,
            bucket_counts: vec![1, 2],
            explicit_bounds: vec![0.5],
            min,
            max,
            ..Default::default()
        };
        let histogram = Histogram {
            data_points: vec![
                point(Some(4.5), Some(0.25), Some(9.5)),
                point(None, None, None),
            ],
            aggregation_temporality: 1,
        };
        let req = metrics_request(vec![resource_metrics(
            "svc",
            vec![metric_of("h", Some(metric::Data::Histogram(histogram)))],
        )]);
        let (points, _, _) = into_points(req).unwrap();
        let expected = |sum, min, max| telemetry::PointValue::Histogram {
            histogram: telemetry::Histogram {
                count: 3,
                sum,
                min,
                max,
                bucket_counts: vec![1, 2],
                explicit_bounds: vec![0.5],
            },
            temporality: telemetry::Temporality::Delta,
        };
        assert_eq!(points[0].value, expected(Some(4.5), Some(0.25), Some(9.5)));
        assert_eq!(points[1].value, expected(None, None, None));
    }

    #[test]
    fn points_of_one_resource_share_the_arc() {
        let gauge = || {
            Some(metric::Data::Gauge(Gauge {
                data_points: vec![number_point(5, None), number_point(6, None)],
            }))
        };
        let req = metrics_request(vec![
            resource_metrics("a", vec![metric_of("x", gauge()), metric_of("y", gauge())]),
            resource_metrics("b", vec![metric_of("x", gauge())]),
        ]);
        let (points, _, _) = into_points(req).unwrap();
        assert!(Arc::ptr_eq(
            &points[0].resource_attributes,
            &points[3].resource_attributes
        ));
        assert!(!Arc::ptr_eq(
            &points[0].resource_attributes,
            &points[4].resource_attributes
        ));
        assert!(Arc::ptr_eq(&points[0].name, &points[1].name));
        assert!(!Arc::ptr_eq(&points[0].name, &points[2].name));
    }

    #[test]
    fn set_aside_points_are_counted_and_not_returned() {
        let set_aside = || SetAside {
            data_points: vec![Empty {}; 3],
        };
        let req = metrics_request(vec![resource_metrics(
            "svc",
            vec![
                metric_of("e", Some(metric::Data::ExponentialHistogram(set_aside()))),
                metric_of("x", Some(metric::Data::ExponentialHistogram(set_aside()))),
                metric_of("none", None),
            ],
        )]);
        let (points, count, mut named) = into_points(req).unwrap();
        assert!(points.is_empty());
        assert_eq!(count, 6);
        named.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(
            named,
            [
                set_aside_metric("svc", "e", "exponential histogram", 3),
                set_aside_metric("svc", "x", "exponential histogram", 3),
            ]
        );
    }

    fn set_aside_metric(
        service: &str,
        name: &str,
        kind: &'static str,
        points: u64,
    ) -> SetAsideMetric {
        SetAsideMetric {
            service: service.into(),
            name: name.into(),
            kind,
            points,
        }
    }

    fn exponential(name: &str, points: usize) -> Metric {
        metric_of(
            name,
            Some(metric::Data::ExponentialHistogram(SetAside {
                data_points: vec![Empty {}; points],
            })),
        )
    }

    fn named_for(resource_metrics: ResourceMetrics) -> Vec<SetAsideMetric> {
        into_points(metrics_request(vec![resource_metrics]))
            .unwrap()
            .2
    }

    #[test]
    fn repeated_set_aside_metric_aggregates() {
        let named = named_for(resource_metrics(
            "svc",
            vec![exponential("s", 2), exponential("s", 3)],
        ));
        assert_eq!(
            named,
            [set_aside_metric("svc", "s", "exponential histogram", 5)]
        );
    }

    #[test]
    fn summaries_translate() {
        let summary = Summary {
            data_points: vec![SummaryDataPoint {
                start_time_unix_nano: 1,
                time_unix_nano: 5,
                count: 3,
                sum: 4.5,
                quantile_values: vec![
                    ValueAtQuantile {
                        quantile: 0.5,
                        value: 1.5,
                    },
                    ValueAtQuantile {
                        quantile: 0.99,
                        value: 2.5,
                    },
                ],
                attributes: vec![kv("k", Value::IntValue(1))],
                flags: 3,
            }],
        };
        let req = metrics_request(vec![resource_metrics(
            "svc",
            vec![metric_of("q", Some(metric::Data::Summary(summary)))],
        )]);
        let (points, set_aside, named) = into_points(req).unwrap();
        assert_eq!((set_aside, named.len()), (0, 0));
        assert_eq!(
            points[0].value,
            telemetry::PointValue::Summary(telemetry::Summary {
                count: 3,
                sum: 4.5,
                quantiles: vec![(0.5, 1.5), (0.99, 2.5)],
            })
        );
        assert_eq!(
            (
                points[0].start_time_unix_nano,
                points[0].time_unix_nano,
                points[0].flags
            ),
            (1, 5, 3)
        );
        assert_eq!(
            points[0].attributes,
            [telemetry::KeyValue {
                key: "k".into(),
                value: Some(telemetry::AnyValue::Int(1)),
            }]
        );
    }

    #[test]
    fn set_aside_service_falls_back_and_first_string_wins() {
        let with_attributes = |attributes| ResourceMetrics {
            resource: Some(Resource { attributes }),
            scope_metrics: vec![ScopeMetrics {
                scope: None,
                metrics: vec![exponential("s", 1)],
            }],
        };
        let service_of = |attributes| named_for(with_attributes(attributes))[0].service.clone();
        assert_eq!(service_of(vec![]), "unknown_service");
        assert_eq!(
            service_of(vec![kv("service.name", Value::IntValue(1))]),
            "unknown_service"
        );
        assert_eq!(
            service_of(vec![
                kv("service.name", Value::IntValue(1)),
                kv("service.name", Value::StringValue("a".into())),
                kv("service.name", Value::StringValue("b".into())),
            ]),
            "a"
        );
    }

    #[test]
    fn set_aside_names_are_truncated() {
        let named = named_for(resource_metrics(
            &"x".repeat(1 << 20),
            vec![exponential(&"é".repeat(200), 1)],
        ));
        assert!(named[0].service.len() <= 128);
        assert!(named[0].name.len() <= 128);
        assert!(!named[0].name.is_empty());
        assert!(named[0].name.chars().all(|c| c == 'é'));
    }

    #[test]
    fn set_aside_list_is_capped_but_total_is_not() {
        let metrics = (0..=MAX_NAMED_SET_ASIDE)
            .map(|i| exponential(&format!("m{i}"), 1))
            .collect();
        let req = metrics_request(vec![resource_metrics("svc", metrics)]);
        let (_, total, named) = into_points(req).unwrap();
        assert_eq!(total, MAX_NAMED_SET_ASIDE as u64 + 1);
        assert_eq!(named.len(), MAX_NAMED_SET_ASIDE);
    }

    #[test]
    fn copying_metric_data_into_every_point_is_bounded() {
        let gauge = Gauge {
            data_points: vec![NumberDataPoint::default(); 100],
        };
        let req = metrics_request(vec![resource_metrics(
            "svc",
            vec![metric_of(
                &"x".repeat(1 << 20),
                Some(metric::Data::Gauge(gauge)),
            )],
        )]);
        assert!(matches!(into_points(req), Err(DecodeError::TooLarge)));
    }

    #[test]
    fn decodes_every_span_field() {
        let attr = [ld(0x0A, b"k"), ld(0x12, &ld(0x0A, b"v"))].concat();
        let event = [
            vec![0x09],
            3u64.to_le_bytes().to_vec(),
            ld(0x12, b"ev"),
            ld(0x1A, &attr),
        ]
        .concat();
        let link = [
            ld(0x0A, &[0xCC; 16]),
            ld(0x12, &[0xDD; 8]),
            ld(0x1A, b"ls"),
            ld(0x22, &attr),
            vec![0x35],
            9u32.to_le_bytes().to_vec(),
        ]
        .concat();
        let status = [ld(0x12, b"bad"), vec![0x18, 2]].concat();
        let span = [
            ld(0x0A, &[0xAA; 16]),
            ld(0x12, &[0xBB; 8]),
            ld(0x1A, b"ts"),
            ld(0x22, &[0xEE; 8]),
            ld(0x2A, b"op"),
            vec![0x30, 2],
            vec![0x39],
            1u64.to_le_bytes().to_vec(),
            vec![0x41],
            2u64.to_le_bytes().to_vec(),
            ld(0x4A, &attr),
            ld(0x5A, &event),
            ld(0x6A, &link),
            ld(0x7A, &status),
            vec![0x85, 0x01],
            0x101u32.to_le_bytes().to_vec(),
        ]
        .concat();
        let scope = [
            ld(0x0A, &[ld(0x0A, b"lib"), ld(0x12, b"1.0")].concat()),
            ld_long(0x12, &span),
        ]
        .concat();
        let res_attr = [ld(0x0A, b"service.name"), ld(0x12, &ld(0x0A, b"svc"))].concat();
        let resource_spans = [ld(0x0A, &ld(0x0A, &res_attr)), ld_long(0x12, &scope)].concat();
        let wire = ld_long(0x0A, &resource_spans);

        let req = decode_traces(&wire, false).unwrap();
        let found = &req.resource_spans[0];
        assert_eq!(
            found.resource.as_ref().unwrap().attributes,
            vec![kv("service.name", Value::StringValue("svc".into()))]
        );
        let scope = found.scope_spans[0].scope.as_ref().unwrap();
        assert_eq!(
            (scope.name.as_str(), scope.version.as_str()),
            ("lib", "1.0")
        );
        let span = &found.scope_spans[0].spans[0];
        let attrs = vec![kv("k", Value::StringValue("v".into()))];
        assert_eq!(span.trace_id, vec![0xAA; 16]);
        assert_eq!(span.span_id, vec![0xBB; 8]);
        assert_eq!(span.trace_state, "ts");
        assert_eq!(span.parent_span_id, vec![0xEE; 8]);
        assert_eq!((span.name.as_str(), span.kind), ("op", 2));
        assert_eq!((span.start_time_unix_nano, span.end_time_unix_nano), (1, 2));
        assert_eq!(span.attributes, attrs);
        assert_eq!(span.flags, 0x101);
        let event = &span.events[0];
        assert_eq!((event.time_unix_nano, event.name.as_str()), (3, "ev"));
        assert_eq!(event.attributes, attrs);
        let link = &span.links[0];
        assert_eq!(link.trace_id, vec![0xCC; 16]);
        assert_eq!(link.span_id, vec![0xDD; 8]);
        assert_eq!((link.trace_state.as_str(), link.flags), ("ls", 9));
        assert_eq!(link.attributes, attrs);
        let status = span.status.as_ref().unwrap();
        assert_eq!((status.message.as_str(), status.code), ("bad", 2));
    }

    fn empty_spans_wire(count: usize) -> Vec<u8> {
        let scope_spans = [0x12, 0x00].repeat(count);
        ld_long(0x0A, &ld_long(0x12, &scope_spans))
    }

    #[test]
    fn too_many_spans_is_too_large() {
        let wire = empty_spans_wire(MAX_SPANS + 1);
        assert!(matches!(
            decode_traces(&wire, false),
            Err(DecodeError::TooLarge)
        ));
    }

    #[test]
    fn exactly_the_span_limit_is_accepted() {
        let wire = empty_spans_wire(MAX_SPANS);
        let req = decode_traces(&wire, false).unwrap();
        assert_eq!(req.resource_spans[0].scope_spans[0].spans.len(), MAX_SPANS);
    }

    #[test]
    fn too_many_span_event_attributes_is_too_large() {
        let event = ld_long(0x5A, &[0x1A, 0x00].repeat(MAX_ITEMS + 50_000));
        let span = ld_long(0x12, &event);
        let resource_spans = ld_long(0x12, &span);
        let wire = ld_long(0x0A, &resource_spans);
        assert!(matches!(
            decode_traces(&wire, false),
            Err(DecodeError::TooLarge)
        ));
    }

    fn id_span(trace_id: &[u8], span_id: &[u8]) -> Span {
        Span {
            trace_id: trace_id.to_vec(),
            span_id: span_id.to_vec(),
            ..Default::default()
        }
    }

    fn good_span() -> Span {
        id_span(&[1; 16], &[2; 8])
    }

    fn resource_spans(service: &str, spans: Vec<Span>) -> ResourceSpans {
        ResourceSpans {
            resource: Some(Resource {
                attributes: vec![kv("service.name", Value::StringValue(service.into()))],
            }),
            scope_spans: vec![ScopeSpans {
                scope: Some(InstrumentationScope {
                    name: "lib".into(),
                    version: "1.0".into(),
                }),
                spans,
            }],
        }
    }

    fn traces_request(resource_spans: Vec<ResourceSpans>) -> ExportTraceServiceRequest {
        ExportTraceServiceRequest { resource_spans }
    }

    #[test]
    fn spans_translate_with_events_links_and_status() {
        let attrs = vec![kv("k", Value::IntValue(1))];
        let span = Span {
            trace_state: "ts".into(),
            parent_span_id: vec![3; 8],
            name: "op".into(),
            kind: 2,
            start_time_unix_nano: 5,
            end_time_unix_nano: 6,
            attributes: attrs.clone(),
            events: vec![SpanEvent {
                time_unix_nano: 7,
                name: "ev".into(),
                attributes: attrs.clone(),
            }],
            links: vec![SpanLink {
                trace_id: vec![4; 16],
                span_id: vec![5; 8],
                trace_state: "ls".into(),
                attributes: attrs,
                flags: 9,
            }],
            status: Some(SpanStatus {
                message: "bad".into(),
                code: 2,
            }),
            flags: 257,
            ..good_span()
        };
        let req = traces_request(vec![resource_spans("svc", vec![span, good_span()])]);
        let (spans, set_aside) = into_spans(req).unwrap();
        assert_eq!(set_aside, 0);
        let kept = &spans[0];
        assert_eq!(kept.trace_id, vec![1; 16]);
        assert_eq!(kept.span_id, vec![2; 8]);
        assert_eq!(kept.parent_span_id, vec![3; 8]);
        assert_eq!((kept.trace_state.as_str(), kept.flags), ("ts", 257));
        assert_eq!((kept.name.as_str(), kept.kind), ("op", 2));
        assert_eq!((kept.start_time_unix_nano, kept.end_time_unix_nano), (5, 6));
        assert_eq!((kept.status_code, kept.status_message.as_str()), (2, "bad"));
        assert_eq!(&*kept.scope_name, "lib");
        assert_eq!(&*kept.scope_version, "1.0");
        let attrs = vec![telemetry::KeyValue {
            key: "k".into(),
            value: Some(telemetry::AnyValue::Int(1)),
        }];
        assert_eq!(kept.attributes, attrs);
        assert_eq!(
            kept.events,
            [telemetry::SpanEvent {
                time_unix_nano: 7,
                name: "ev".into(),
                attributes: attrs.clone(),
            }]
        );
        assert_eq!(
            kept.links,
            [telemetry::SpanLink {
                trace_id: vec![4; 16],
                span_id: vec![5; 8],
                trace_state: "ls".into(),
                attributes: attrs,
                flags: 9,
            }]
        );
        assert_eq!(spans[1].status_code, 0);
        assert_eq!(spans[1].status_message, "");
    }

    #[test]
    fn spans_of_one_resource_share_the_arc() {
        let req = traces_request(vec![
            resource_spans("a", vec![good_span(), good_span()]),
            resource_spans("b", vec![good_span()]),
        ]);
        let (spans, _) = into_spans(req).unwrap();
        assert!(Arc::ptr_eq(
            &spans[0].resource_attributes,
            &spans[1].resource_attributes
        ));
        assert!(!Arc::ptr_eq(
            &spans[0].resource_attributes,
            &spans[2].resource_attributes
        ));
        assert!(Arc::ptr_eq(&spans[0].scope_name, &spans[1].scope_name));
    }

    #[test]
    fn spans_with_invalid_ids_are_set_aside_and_counted() {
        let bad_ids: [&[u8]; 3] = [&[], &[1; 3], &[0; 16]];
        let mut spans = vec![good_span()];
        for bad in bad_ids {
            spans.push(id_span(bad, &[2; 8]));
        }
        let bad_span_ids: [&[u8]; 3] = [&[], &[2; 3], &[0; 8]];
        for bad in bad_span_ids {
            spans.push(id_span(&[1; 16], bad));
        }
        let (kept, set_aside) =
            into_spans(traces_request(vec![resource_spans("svc", spans)])).unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(set_aside, 6);
    }

    #[test]
    fn copying_scope_data_into_every_span_is_bounded() {
        let req = traces_request(vec![ResourceSpans {
            resource: None,
            scope_spans: vec![ScopeSpans {
                scope: Some(InstrumentationScope {
                    name: "x".repeat(1 << 20),
                    version: String::new(),
                }),
                spans: vec![good_span(); 100],
            }],
        }]);
        assert!(matches!(into_spans(req), Err(DecodeError::TooLarge)));
    }
}
