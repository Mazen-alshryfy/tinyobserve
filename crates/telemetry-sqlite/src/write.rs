use std::collections::BTreeMap;
use std::sync::Arc;

use prost::Message;
use rusqlite::params;

use crate::codec::{
    any_to_wire, encode_attributes, encode_events, encode_links, encode_sorted, series_id,
    series_parts, value_to_sql,
};
use crate::days::day;
use crate::{Error, MAX_CACHED_FILES, SqliteStore};
#[cfg(any(test, all(feature = "fault-injection", debug_assertions)))]
use crate::{FAIL_WRITE, PANIC_WRITER};
use tinyobserve_telemetry::{KeyValue, LogRecord, Point, Signal, Span};

impl SqliteStore {
    fn write_days<T>(
        &mut self,
        signal: Signal,
        items: &[T],
        key: fn(&T) -> (u64, &Arc<[KeyValue]>),
        encode: fn(&[KeyValue]) -> Vec<u8>,
        sql: &[&str],
        mut insert: impl FnMut(&mut [rusqlite::Statement<'_>], &T, &[u8]) -> Result<(), Error>,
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
        // ponytail: commits across day files aren't atomic; a failure after the first commit makes a retry duplicate earlier days
        for (day, items) in &by_day {
            let Some(conn) = self.connections.get_mut(&(signal, day.clone())) else {
                continue;
            };
            let tx = conn.transaction()?;
            {
                let mut statements = sql
                    .iter()
                    .map(|sql| tx.prepare(sql))
                    .collect::<Result<Vec<_>, _>>()?;
                for item in items {
                    let resource_attributes = key(item).1;
                    let resource = match last_resource.take() {
                        Some(cached) if Arc::ptr_eq(&cached.0, resource_attributes) => cached,
                        _ => (Arc::clone(resource_attributes), encode(resource_attributes)),
                    };
                    insert(&mut statements, item, &resource.1)?;
                    last_resource = Some(resource);
                }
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
            |statements, record, resource| {
                statements[0].execute(params![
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
            |statements, point, resource| {
                let attributes = encode_sorted(&point.attributes);
                let (kind, monotonic, temporality) = series_parts(&point.value);
                let id = series_id(point, resource, &attributes);
                statements[0].execute(params![
                    id,
                    &*point.name,
                    &*point.unit,
                    kind,
                    monotonic,
                    temporality,
                    resource,
                    attributes,
                ])?;
                statements[1].execute(params![
                    id,
                    i64::try_from(point.time_unix_nano)?,
                    i64::try_from(point.start_time_unix_nano)?,
                    i64::from(point.flags),
                    value_to_sql(&point.value),
                ])?;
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
            |statements, span, resource| {
                statements[0].execute(params![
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
