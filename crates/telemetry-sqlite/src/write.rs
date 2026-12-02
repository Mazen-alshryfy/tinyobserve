use std::collections::BTreeMap;
use std::sync::Arc;

use prost::Message;
use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{Statement, ToSql, params};

use crate::codec::{
    FNV_OFFSET, any_to_wire, encode_attributes, encode_events, encode_links, encode_sorted, fnv,
    series_id, series_parts, value_to_sql,
};
use crate::days::day;
use crate::{Error, MAX_CACHED_FILES, SqliteStore};
#[cfg(any(test, all(feature = "fault-injection", debug_assertions)))]
use crate::{FAIL_WRITE, PANIC_WRITER};
use tinyobserve_telemetry::{KeyValue, LogRecord, Point, Signal, Span};

/// The prepared statements of one day file, hashing every bound parameter into the batch key.
struct Rows<'a> {
    statements: Vec<Statement<'a>>,
    key: u64,
}

impl Rows<'_> {
    fn execute(&mut self, index: usize, params: &[&dyn ToSql]) -> Result<(), Error> {
        self.key = fnv(self.key, &(index as u64).to_le_bytes());
        self.key = fnv(self.key, &(params.len() as u64).to_le_bytes());
        for param in params {
            let output = param.to_sql()?;
            let value = match &output {
                ToSqlOutput::Borrowed(value) => *value,
                ToSqlOutput::Owned(value) => ValueRef::from(value),
                _ => return Err(std::io::Error::other("unsupported bound parameter").into()),
            };
            self.key = match value {
                ValueRef::Null => fnv(self.key, &[0]),
                ValueRef::Integer(v) => fnv(fnv(self.key, &[1]), &v.to_le_bytes()),
                ValueRef::Real(v) => fnv(fnv(self.key, &[2]), &v.to_bits().to_le_bytes()),
                ValueRef::Text(v) => {
                    fnv(fnv(fnv(self.key, &[3]), &(v.len() as u64).to_le_bytes()), v)
                }
                ValueRef::Blob(v) => {
                    fnv(fnv(fnv(self.key, &[4]), &(v.len() as u64).to_le_bytes()), v)
                }
            };
        }
        self.statements[index].execute(params)?;
        Ok(())
    }
}

impl SqliteStore {
    fn write_days<T>(
        &mut self,
        signal: Signal,
        items: &[T],
        key: fn(&T) -> (u64, &Arc<[KeyValue]>),
        encode: fn(&[KeyValue]) -> Vec<u8>,
        sql: &[&str],
        mut insert: impl FnMut(&mut Rows<'_>, &T, &[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if self.connections.len() > MAX_CACHED_FILES {
            self.connections.clear();
        }

        let mut by_day: BTreeMap<String, Vec<&T>> = BTreeMap::new();
        for item in items {
            by_day.entry(day(key(item).0)).or_default().push(item);
        }
        for day in by_day.keys() {
            self.ensure_open(signal, day)?;
        }

        let mut last_resource: Option<(Arc<[KeyValue]>, Vec<u8>)> = None;
        // A retry finds its key in the days already committed, so those rows are rolled back
        // instead of stored twice.
        for (day, items) in &by_day {
            let Some(conn) = self.connections.get_mut(&(signal, day.clone())) else {
                continue;
            };
            let tx = conn.transaction()?;
            let batch;
            {
                let mut rows = Rows {
                    statements: sql
                        .iter()
                        .map(|sql| tx.prepare(sql))
                        .collect::<Result<Vec<_>, _>>()?,
                    key: FNV_OFFSET,
                };
                for item in items {
                    let resource_attributes = key(item).1;
                    let resource = match last_resource.take() {
                        Some(cached) if Arc::ptr_eq(&cached.0, resource_attributes) => cached,
                        _ => (Arc::clone(resource_attributes), encode(resource_attributes)),
                    };
                    insert(&mut rows, item, &resource.1)?;
                    last_resource = Some(resource);
                }
                batch = rows.key;
            }
            let new = tx.execute(
                "INSERT OR IGNORE INTO batches(key) VALUES (?1)",
                [batch.cast_signed()],
            )?;
            if new == 0 {
                tx.rollback()?;
                continue;
            }
            tx.commit()?;
        }
        Ok(())
    }

    pub(crate) fn append(&mut self, records: &[LogRecord]) -> Result<(), Error> {
        // Test-only triggers, absent from release builds.
        #[cfg(any(test, all(feature = "fault-injection", debug_assertions)))]
        for record in records {
            assert!(
                record.severity_text != PANIC_WRITER,
                "fault injection: writer panic"
            );
            if record.severity_text == FAIL_WRITE {
                return Err(std::io::Error::other("injected write failure").into());
            }
        }
        self.write_days(
            Signal::Logs,
            records,
            |record| (record.time_unix_nano, &record.resource_attributes),
            encode_attributes,
            &["INSERT INTO logs(time, observed, severity_number, severity_text, scope_name,
                        scope_version, body, attributes, resource_attributes, trace_id, span_id, flags)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)"],
            |rows, record, resource| {
                rows.execute(0, params![
                    i64::try_from(record.time_unix_nano)?,
                    i64::try_from(record.observed_time_unix_nano)?,
                    record.severity_number,
                    record.severity_text,
                    record.scope_name,
                    record.scope_version,
                    record
                        .body
                        .as_ref()
                        .map(|body| any_to_wire(body).encode_to_vec()),
                    encode_attributes(&record.attributes),
                    resource,
                    record.trace_id,
                    record.span_id,
                    i64::from(record.flags),
                ])?;
                Ok(())
            },
        )
    }

    pub(crate) fn append_metrics(&mut self, points: &[Point]) -> Result<(), Error> {
        self.write_days(
            Signal::Metrics,
            points,
            |point| (point.time_unix_nano, &point.resource_attributes),
            encode_sorted,
            &[
                "INSERT OR IGNORE INTO series(id, name, unit, kind, monotonic, temporality,
                        resource_attributes, attributes)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                "INSERT INTO points(series, time, start_time, flags, value)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
            ],
            |rows, point, resource| {
                let attributes = encode_sorted(&point.attributes);
                let (kind, monotonic, temporality) = series_parts(&point.value);
                let id = series_id(point, resource, &attributes);
                rows.execute(
                    0,
                    params![
                        id,
                        &*point.name,
                        &*point.unit,
                        kind,
                        monotonic,
                        temporality,
                        resource,
                        attributes,
                    ],
                )?;
                rows.execute(
                    1,
                    params![
                        id,
                        i64::try_from(point.time_unix_nano)?,
                        i64::try_from(point.start_time_unix_nano)?,
                        i64::from(point.flags),
                        value_to_sql(&point.value),
                    ],
                )?;
                Ok(())
            },
        )
    }

    pub(crate) fn append_traces(&mut self, spans: &[Span]) -> Result<(), Error> {
        self.write_days(
            Signal::Traces,
            spans,
            |span| (span.start_time_unix_nano, &span.resource_attributes),
            encode_attributes,
            &["INSERT INTO spans(trace_id, span_id, parent_span_id, trace_state, flags, name,
                        kind, start_time, end_time, status_code, status_message, scope_name,
                        scope_version, attributes, resource_attributes, events, links)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)"],
            |rows, span, resource| {
                rows.execute(0, params![
                    span.trace_id,
                    span.span_id,
                    span.parent_span_id,
                    span.trace_state,
                    i64::from(span.flags),
                    span.name,
                    span.kind,
                    i64::try_from(span.start_time_unix_nano)?,
                    i64::try_from(span.end_time_unix_nano)?,
                    span.status_code,
                    span.status_message,
                    &*span.scope_name,
                    &*span.scope_version,
                    encode_attributes(&span.attributes),
                    resource,
                    encode_events(&span.events),
                    encode_links(&span.links),
                ])?;
                Ok(())
            },
        )
    }
}

#[cfg(test)]
mod tests;
