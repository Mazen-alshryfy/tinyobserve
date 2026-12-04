use std::sync::Arc;

use prost::Message;

use crate::read::kind_from_sql;
use crate::schema::{KIND_GAUGE, KIND_HISTOGRAM, KIND_SUM, KIND_SUMMARY};
use crate::{Error, wire};
use tinyobserve_telemetry::{
    self as telemetry, AnyValue, KeyValue, LogRecord, MetricKind, Number, Point, PointValue, Span,
    SpanEvent, SpanLink, Temporality,
};

pub(crate) fn any_to_wire(value: &AnyValue) -> wire::AnyValue {
    use wire::any_value::Value;
    wire::AnyValue {
        value: match value {
            AnyValue::Empty => None,
            AnyValue::String(v) => Some(Value::String(v.clone())),
            AnyValue::Bool(v) => Some(Value::Bool(*v)),
            AnyValue::Int(v) => Some(Value::Int(*v)),
            AnyValue::Double(v) => Some(Value::Double(*v)),
            AnyValue::Array(v) => Some(Value::Array(wire::ArrayValue {
                values: v.iter().map(any_to_wire).collect(),
            })),
            AnyValue::KeyValueList(v) => Some(Value::Kvlist(wire::KeyValueList {
                values: v.iter().map(key_value_to_wire).collect(),
            })),
            AnyValue::Bytes(v) => Some(Value::Bytes(v.clone())),
        },
    }
}

fn key_value_to_wire(kv: &KeyValue) -> wire::KeyValue {
    wire::KeyValue {
        key: kv.key.clone(),
        value: kv.value.as_ref().map(any_to_wire),
    }
}

pub(crate) fn any_from_wire(value: wire::AnyValue) -> AnyValue {
    use wire::any_value::Value;
    match value.value {
        None => AnyValue::Empty,
        Some(Value::String(v)) => AnyValue::String(v),
        Some(Value::Bool(v)) => AnyValue::Bool(v),
        Some(Value::Int(v)) => AnyValue::Int(v),
        Some(Value::Double(v)) => AnyValue::Double(v),
        Some(Value::Array(v)) => AnyValue::Array(v.values.into_iter().map(any_from_wire).collect()),
        Some(Value::Kvlist(v)) => {
            AnyValue::KeyValueList(v.values.into_iter().map(key_value_from_wire).collect())
        }
        Some(Value::Bytes(v)) => AnyValue::Bytes(v),
    }
}

fn key_value_from_wire(kv: wire::KeyValue) -> KeyValue {
    KeyValue {
        key: kv.key,
        value: kv.value.map(any_from_wire),
    }
}

pub(crate) fn encode_attributes(attributes: &[KeyValue]) -> Vec<u8> {
    wire::KeyValueList {
        values: attributes.iter().map(key_value_to_wire).collect(),
    }
    .encode_to_vec()
}

/// Sorted by key, so the order a client sent attributes in does not split a Series.
pub(crate) fn encode_sorted(attributes: &[KeyValue]) -> Vec<u8> {
    let mut sorted: Vec<&KeyValue> = attributes.iter().collect();
    sorted.sort_by(|a, b| a.key.cmp(&b.key));
    wire::KeyValueList {
        values: sorted.into_iter().map(key_value_to_wire).collect(),
    }
    .encode_to_vec()
}

pub(crate) fn encode_events(events: &[SpanEvent]) -> Vec<u8> {
    wire::Events {
        events: events
            .iter()
            .map(|event| wire::Event {
                time_unix_nano: event.time_unix_nano,
                name: event.name.clone(),
                attributes: event.attributes.iter().map(key_value_to_wire).collect(),
            })
            .collect(),
    }
    .encode_to_vec()
}

pub(crate) fn encode_links(links: &[SpanLink]) -> Vec<u8> {
    wire::Links {
        links: links
            .iter()
            .map(|link| wire::Link {
                trace_id: link.trace_id.clone(),
                span_id: link.span_id.clone(),
                trace_state: link.trace_state.clone(),
                attributes: link.attributes.iter().map(key_value_to_wire).collect(),
                flags: link.flags,
            })
            .collect(),
    }
    .encode_to_vec()
}

fn temporality_to_sql(temporality: Temporality) -> i64 {
    match temporality {
        Temporality::Unspecified => 0,
        Temporality::Delta => 1,
        Temporality::Cumulative => 2,
    }
}

pub(crate) fn corrupt(what: &str) -> Error {
    std::io::Error::other(format!("corrupt metrics row: {what}")).into()
}

pub(crate) fn temporality_from_sql(value: i64) -> Result<Temporality, Error> {
    match value {
        0 => Ok(Temporality::Unspecified),
        1 => Ok(Temporality::Delta),
        2 => Ok(Temporality::Cumulative),
        _ => Err(corrupt("temporality")),
    }
}

/// Kind, monotonic and temporality as stored in the series row.
pub(crate) fn series_parts(value: &PointValue) -> (i64, bool, i64) {
    match value {
        PointValue::Gauge(_) => (KIND_GAUGE, false, 0),
        PointValue::Sum {
            monotonic,
            temporality,
            ..
        } => (KIND_SUM, *monotonic, temporality_to_sql(*temporality)),
        PointValue::Histogram { temporality, .. } => {
            (KIND_HISTOGRAM, false, temporality_to_sql(*temporality))
        }
        PointValue::Summary(_) => (KIND_SUMMARY, false, 0),
    }
}

/// FNV-1a 64 over length-prefixed fields. Changing it orphans every stored Series, so a test pins it.
#[allow(clippy::cast_sign_loss)] // the discriminants are small and non-negative
pub(crate) fn series_id(point: &Point, resource: &[u8], attributes: &[u8]) -> i64 {
    let (kind, monotonic, temporality) = series_parts(&point.value);
    let small = |n: i64| u8::try_from(n).expect("series discriminants fit in a byte");
    let labels = [small(kind), u8::from(monotonic), small(temporality)];
    let fields: [&[u8]; 5] = [
        point.name.as_bytes(),
        point.unit.as_bytes(),
        &labels,
        resource,
        attributes,
    ];
    let mut hash = FNV_OFFSET;
    for field in fields {
        hash = fnv(hash, &(field.len() as u64).to_le_bytes());
        hash = fnv(hash, field);
    }
    hash.cast_signed()
}

pub(crate) const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

pub(crate) fn fnv(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn number_to_sql(number: Number) -> rusqlite::types::Value {
    use rusqlite::types::Value;
    match number {
        Number::Int(v) => Value::Integer(v),
        Number::Double(v) if v.is_nan() => Value::Null,
        Number::Double(v) => Value::Real(v),
    }
}

pub(crate) fn value_to_sql(value: &PointValue) -> rusqlite::types::Value {
    match value {
        PointValue::Gauge(number) | PointValue::Sum { value: number, .. } => number_to_sql(*number),
        PointValue::Histogram { histogram, .. } => rusqlite::types::Value::Blob(
            wire::Histogram {
                count: histogram.count,
                sum: histogram.sum,
                bucket_counts: histogram.bucket_counts.clone(),
                explicit_bounds: histogram.explicit_bounds.clone(),
                min: histogram.min,
                max: histogram.max,
            }
            .encode_to_vec(),
        ),
        PointValue::Summary(summary) => rusqlite::types::Value::Blob(
            wire::Summary {
                count: summary.count,
                sum: summary.sum,
                quantile_values: summary
                    .quantiles
                    .iter()
                    .map(|&(quantile, value)| wire::ValueAtQuantile { quantile, value })
                    .collect(),
            }
            .encode_to_vec(),
        ),
    }
}

pub(crate) fn read_value(
    name: &str,
    kind: MetricKind,
    value: rusqlite::types::Value,
) -> Result<PointValue, Error> {
    use rusqlite::types::Value;
    let number = |value: Value| match value {
        Value::Integer(v) => Ok(Number::Int(v)),
        Value::Real(v) => Ok(Number::Double(v)),
        Value::Null => Ok(Number::Double(f64::NAN)),
        _ => Err(corrupt("value")),
    };
    Ok(match kind {
        MetricKind::Gauge => PointValue::Gauge(number(value)?),
        MetricKind::Sum {
            monotonic,
            temporality,
        } => PointValue::Sum {
            value: number(value)?,
            monotonic,
            temporality,
        },
        MetricKind::Histogram { temporality } => {
            let Value::Blob(blob) = value else {
                return Err(corrupt("value"));
            };
            let histogram = wire::Histogram::decode(blob.as_slice())?;
            if histogram.explicit_bounds.len().checked_add(1) != Some(histogram.bucket_counts.len())
            {
                return Err(corrupt(&format!(
                    "histogram `{name}` has {} bucket counts for {} bounds",
                    histogram.bucket_counts.len(),
                    histogram.explicit_bounds.len(),
                )));
            }
            PointValue::Histogram {
                histogram: telemetry::Histogram {
                    count: histogram.count,
                    sum: histogram.sum,
                    min: histogram.min,
                    max: histogram.max,
                    bucket_counts: histogram.bucket_counts,
                    explicit_bounds: histogram.explicit_bounds,
                },
                temporality,
            }
        }
        MetricKind::Summary => {
            let Value::Blob(blob) = value else {
                return Err(corrupt("value"));
            };
            let summary = wire::Summary::decode(blob.as_slice())?;
            PointValue::Summary(telemetry::Summary {
                count: summary.count,
                sum: summary.sum,
                quantiles: summary
                    .quantile_values
                    .into_iter()
                    .map(|q| (q.quantile, q.value))
                    .collect(),
            })
        }
    })
}

pub(crate) fn read_point(row: &rusqlite::Row<'_>) -> Result<Point, Error> {
    let name = row.get::<_, String>(0)?;
    let temporality = temporality_from_sql(row.get(4)?)?;
    let kind = kind_from_sql(row.get(2)?, row.get(3)?, temporality)?;
    let value = read_value(&name, kind, row.get(10)?)?;
    Ok(Point {
        name: name.into(),
        unit: row.get::<_, String>(1)?.into(),
        resource_attributes: Arc::from(decode_attributes(&row.get::<_, Vec<u8>>(5)?)?),
        attributes: decode_attributes(&row.get::<_, Vec<u8>>(6)?)?,
        start_time_unix_nano: u64::try_from(row.get::<_, i64>(7)?)?,
        time_unix_nano: u64::try_from(row.get::<_, i64>(8)?)?,
        flags: u32::try_from(row.get::<_, i64>(9)?)?,
        value,
    })
}

pub(crate) fn read_span(row: &rusqlite::Row<'_>) -> Result<Span, Error> {
    let events = wire::Events::decode(row.get::<_, Vec<u8>>(15)?.as_slice())?;
    let links = wire::Links::decode(row.get::<_, Vec<u8>>(16)?.as_slice())?;
    Ok(Span {
        trace_id: row.get(0)?,
        span_id: row.get(1)?,
        parent_span_id: row.get(2)?,
        trace_state: row.get(3)?,
        flags: u32::try_from(row.get::<_, i64>(4)?)?,
        name: row.get(5)?,
        kind: row.get(6)?,
        start_time_unix_nano: u64::try_from(row.get::<_, i64>(7)?)?,
        end_time_unix_nano: u64::try_from(row.get::<_, i64>(8)?)?,
        status_code: row.get(9)?,
        status_message: row.get(10)?,
        scope_name: row.get::<_, String>(11)?.into(),
        scope_version: row.get::<_, String>(12)?.into(),
        attributes: decode_attributes(&row.get::<_, Vec<u8>>(13)?)?,
        resource_attributes: Arc::from(decode_attributes(&row.get::<_, Vec<u8>>(14)?)?),
        events: events
            .events
            .into_iter()
            .map(|event| SpanEvent {
                time_unix_nano: event.time_unix_nano,
                name: event.name,
                attributes: event
                    .attributes
                    .into_iter()
                    .map(key_value_from_wire)
                    .collect(),
            })
            .collect(),
        links: links
            .links
            .into_iter()
            .map(|link| SpanLink {
                trace_id: link.trace_id,
                span_id: link.span_id,
                trace_state: link.trace_state,
                attributes: link
                    .attributes
                    .into_iter()
                    .map(key_value_from_wire)
                    .collect(),
                flags: link.flags,
            })
            .collect(),
    })
}

pub(crate) fn decode_attributes(blob: &[u8]) -> Result<Vec<KeyValue>, Error> {
    Ok(wire::KeyValueList::decode(blob)?
        .values
        .into_iter()
        .map(key_value_from_wire)
        .collect())
}

pub(crate) fn read_record(row: &rusqlite::Row<'_>) -> Result<LogRecord, Error> {
    let body: Option<Vec<u8>> = row.get(6)?;
    Ok(LogRecord {
        time_unix_nano: u64::try_from(row.get::<_, i64>(0)?)?,
        observed_time_unix_nano: u64::try_from(row.get::<_, i64>(1)?)?,
        severity_number: row.get(2)?,
        severity_text: row.get(3)?,
        scope_name: row.get::<_, String>(4)?.into(),
        scope_version: row.get::<_, String>(5)?.into(),
        body: body
            .map(|blob| wire::AnyValue::decode(blob.as_slice()).map(any_from_wire))
            .transpose()?,
        attributes: decode_attributes(&row.get::<_, Vec<u8>>(7)?)?,
        resource_attributes: Arc::from(decode_attributes(&row.get::<_, Vec<u8>>(8)?)?),
        trace_id: row.get(9)?,
        span_id: row.get(10)?,
        flags: u32::try_from(row.get::<_, i64>(11)?)?,
    })
}

#[cfg(test)]
mod series_id_tests {
    use super::*;

    #[test]
    fn series_id_is_pinned() {
        let point = Point {
            name: "http.requests".into(),
            unit: "1".into(),
            resource_attributes: Arc::from(vec![]),
            attributes: vec![],
            start_time_unix_nano: 0,
            time_unix_nano: 0,
            flags: 0,
            value: PointValue::Sum {
                value: Number::Int(1),
                monotonic: true,
                temporality: Temporality::Cumulative,
            },
        };
        assert_eq!(
            series_id(&point, b"res", b"attrs"),
            4_718_263_856_945_159_666
        );
    }
}
