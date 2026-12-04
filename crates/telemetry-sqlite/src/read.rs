use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use prost::Message;
use rusqlite::{Connection, OpenFlags, params};

use crate::codec::{
    any_from_wire, corrupt, decode_attributes, read_point, read_record, read_span, read_value,
    temporality_from_sql,
};
use crate::days::day_name;
use crate::files::{MAIN_EXT, lock, owned_days};
use crate::schema::{
    IS_ROOT, KIND_GAUGE, KIND_HISTOGRAM, KIND_SUM, KIND_SUMMARY, SPAN_COLUMNS, SPAN_SIZE,
};
use crate::{
    BASELINE_DAYS, Budget, DEFAULT_BUDGET, Error, MAX_TRACE_SPANS, NANOS_PER_DAY,
    SEARCH_BUSY_TIMEOUT, SqliteStore, wire,
};
use tinyobserve_telemetry::{
    self as telemetry, Aggregator, AnyValue, Cursor, KeyValue, LogCount, LogCountQuery, LogCounter,
    LogRecord, MetricKind, MetricLimits, MetricQuery, MetricResult, Page, Point, Query, QueryError,
    Signal, Span, Temporality, Trace, TracePage, TraceQuery, TraceRoot, TraceSummary,
};

impl SqliteStore {
    /// Every span of `trace_id` in every day file, ascending by start time.
    pub fn scan_trace(&self, trace_id: &[u8]) -> Result<Vec<Span>, Error> {
        let _guard = lock(&self.files);
        let dir = self.root.join(Signal::Traces.as_str());
        let mut out = Vec::new();
        for (index, owned) in owned_days(&dir, u64::MAX)? {
            if !owned.contains(&MAIN_EXT) {
                continue;
            }
            let path = self.path(Signal::Traces, &day_name(index));
            let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
            let mut select = conn.prepare(&format!(
                "SELECT {SPAN_COLUMNS} FROM spans WHERE trace_id = ?1 ORDER BY start_time, rowid"
            ))?;
            let mut rows = select.query(params![trace_id])?;
            while let Some(row) = rows.next()? {
                out.push(read_span(row)?);
            }
        }
        Ok(out)
    }

    /// Read-only connections to every traces day file, ascending. `None` when cancelled.
    // ponytail: one open file per retained day; reopen per use if retention grows past the fd limit
    fn trace_days(
        &self,
        cancelled: &impl Fn() -> bool,
        deadline: &Deadline,
    ) -> Result<Option<Vec<Connection>>, Error> {
        let dir = self.root.join(Signal::Traces.as_str());
        let mut conns = Vec::new();
        for (index, owned) in owned_days(&dir, u64::MAX)? {
            if !owned.contains(&MAIN_EXT) {
                continue;
            }
            if cancelled() {
                return Ok(None);
            }
            let path = self.path(Signal::Traces, &day_name(index));
            conns.push(open_read_only(&path, deadline)?);
        }
        Ok(Some(conns))
    }

    /// One trace with its exact summary and its earliest spans. `None` when the trace is
    /// unknown or the read was cancelled.
    pub fn trace(
        &self,
        trace_id: &[u8],
        cancelled: impl Fn() -> bool,
    ) -> Result<Option<Trace>, Error> {
        self.trace_capped(
            trace_id,
            MAX_TRACE_SPANS,
            DEFAULT_BUDGET.kept_bytes,
            cancelled,
        )
    }

    pub(crate) fn trace_capped(
        &self,
        trace_id: &[u8],
        max_spans: usize,
        max_bytes: usize,
        cancelled: impl Fn() -> bool,
    ) -> Result<Option<Trace>, Error> {
        let _guard = lock(&self.files);
        let mut work = Work::new(self.statement_deadline);
        let Some(conns) = self.trace_days(&cancelled, &work.deadline)? else {
            return Ok(None);
        };
        let Some(summary) = summarize(&conns, trace_id, &cancelled, &mut work)? else {
            return Ok(None);
        };
        let mut spans = Vec::new();
        let mut bytes = 0usize;
        'days: for conn in &conns {
            if cancelled() {
                return Ok(None);
            }
            work.deadline.arm();
            let mut select = conn.prepare(&format!(
                "SELECT {SPAN_COLUMNS}, {SPAN_SIZE} FROM spans
                 WHERE trace_id = ?1 ORDER BY start_time, rowid"
            ))?;
            let mut rows = select.query(params![trace_id])?;
            while let Some(row) = {
                work.deadline.arm();
                rows.next()?
            } {
                if cancelled() {
                    return Ok(None);
                }
                let size = usize::try_from(row.get::<_, i64>(17)?)?;
                if !spans.is_empty() && (spans.len() == max_spans || bytes + size > max_bytes) {
                    break 'days;
                }
                bytes += size;
                spans.push(read_span(row)?);
            }
        }
        Ok(Some(Trace { summary, spans }))
    }

    /// Points with `time_unix_nano` in `range`, ascending by time.
    pub fn scan_metrics(&self, range: Range<u64>) -> Result<Vec<Point>, Error> {
        let _guard = lock(&self.files);
        if range.start >= range.end {
            return Ok(Vec::new());
        }
        let start = i64::try_from(range.start).unwrap_or(i64::MAX);
        let last = i64::try_from(range.end - 1).unwrap_or(i64::MAX);
        let mut out = Vec::new();
        for day_index in
            range.start / NANOS_PER_DAY..=telemetry::nanos_from_sql(last)? / NANOS_PER_DAY
        {
            let path = self.path(Signal::Metrics, &day_name(day_index));
            if !path.exists() {
                continue;
            }
            let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
            let mut select = conn.prepare(
                "SELECT s.name, s.unit, s.kind, s.monotonic, s.temporality, s.resource_attributes,
                    s.attributes, p.start_time, p.time, p.flags, p.value
                 FROM points p JOIN series s ON s.id = p.series
                 WHERE p.time >= ?1 AND p.time <= ?2 ORDER BY p.time, p.rowid",
            )?;
            let mut rows = select.query(params![start, last])?;
            while let Some(row) = rows.next()? {
                out.push(read_point(row)?);
            }
        }
        Ok(out)
    }

    fn open_metrics_day(
        &self,
        day_index: u64,
        deadline: &Deadline,
    ) -> Result<Option<Connection>, Error> {
        let path = self.path(Signal::Metrics, &day_name(day_index));
        if !path.exists() {
            return Ok(None);
        }
        open_read_only(&path, deadline).map(Some)
    }

    /// Streams the matching points of every day file into the aggregator. A cancelled
    /// query returns the timestamps with no groups.
    pub fn aggregate_metrics(
        &self,
        query: &MetricQuery,
        limits: MetricLimits,
        max_rows: usize,
        cancelled: impl Fn() -> bool,
    ) -> Result<MetricResult, Error> {
        let deadline = Deadline::new(self.statement_deadline);
        let mut aggregator = Aggregator::new(query, limits)?;
        let empty =
            || -> Result<MetricResult, Error> { Ok(Aggregator::new(query, limits)?.finish()) };
        let start = i64::try_from(query.start_unix_nano).unwrap_or(i64::MAX);
        let last = (query.end_unix_nano - 1).min(i64::MAX as u64);
        let first_day = query.start_unix_nano / NANOS_PER_DAY;
        let last_day = last / NANOS_PER_DAY;
        let mut kinds: HashMap<u64, MetricKind> = HashMap::new();
        // Tracked ids per day file, ascending. Bounded by the aggregator's series limit.
        let mut tracked: Vec<(u64, Vec<u64>)> = Vec::new();
        let mut rows_read = 0usize;

        for day_index in first_day..=last_day {
            if cancelled() {
                return empty();
            }
            let _guard = lock(&self.files);
            let Some(conn) = self.open_metrics_day(day_index, &deadline)? else {
                continue;
            };
            // ponytail: series is scanned per day without a name index; add series_name ON
            // series(name) to METRICS_SCHEMA (new files only) at tens of thousands per day.
            let mut select = conn.prepare(
                "SELECT id, kind, monotonic, temporality, resource_attributes, attributes
                 FROM series WHERE name = ?1 ORDER BY id",
            )?;
            let mut rows = select.query(params![query.name])?;
            let mut ids = Vec::new();
            while let Some(row) = rows.next()? {
                if cancelled() {
                    return empty();
                }
                let id = row.get::<_, i64>(0)?.cast_unsigned();
                if aggregator.tracks(id) {
                    ids.push(id);
                    continue;
                }
                let temporality = temporality_from_sql(row.get(3)?)?;
                let kind = kind_from_sql(row.get(1)?, row.get(2)?, temporality)?;
                let resource = decode_attributes(&row.get::<_, Vec<u8>>(4)?)?;
                let attributes = decode_attributes(&row.get::<_, Vec<u8>>(5)?)?;
                if aggregator.series(id, kind, &resource, &attributes)? {
                    kinds.insert(id, kind);
                    ids.push(id);
                }
            }
            tracked.push((day_index, ids));
        }

        let baseline = aggregator.baseline_series();
        if !baseline.is_empty() {
            for back in 0..=BASELINE_DAYS {
                let Some(day_index) = first_day.checked_sub(back) else {
                    break;
                };
                if cancelled() {
                    return empty();
                }
                let _guard = lock(&self.files);
                let Some(conn) = self.open_metrics_day(day_index, &deadline)? else {
                    continue;
                };
                let mut select = conn.prepare(
                    "SELECT time, start_time, flags, value FROM points
                     WHERE series = ?1 AND time < ?2 ORDER BY time DESC, rowid DESC",
                )?;
                for id in &baseline {
                    if aggregator.has_baseline(*id) {
                        continue;
                    }
                    if cancelled() {
                        return empty();
                    }
                    let mut rows = select.query(params![id.cast_signed(), start])?;
                    while let Some(row) = rows.next()? {
                        if cancelled() {
                            return empty();
                        }
                        count_row(&mut rows_read, max_rows)?;
                        feed_point(&mut aggregator, &query.name, *id, kinds[id], row)?;
                        if aggregator.has_baseline(*id) {
                            break;
                        }
                    }
                }
            }
        }

        for (day_index, ids) in tracked {
            if cancelled() {
                return empty();
            }
            let _guard = lock(&self.files);
            let Some(conn) = self.open_metrics_day(day_index, &deadline)? else {
                continue;
            };
            let mut select = conn.prepare(
                "SELECT time, start_time, flags, value FROM points
                 WHERE series = ?1 AND time >= ?2 AND time <= ?3 ORDER BY time, rowid",
            )?;
            for id in ids {
                if cancelled() {
                    return empty();
                }
                let mut rows = select.query(params![
                    id.cast_signed(),
                    start,
                    telemetry::nanos_to_sql(last)?
                ])?;
                while let Some(row) = rows.next()? {
                    if cancelled() {
                        return empty();
                    }
                    count_row(&mut rows_read, max_rows)?;
                    feed_point(&mut aggregator, &query.name, id, kinds[&id], row)?;
                }
            }
        }
        Ok(aggregator.finish())
    }

    /// Distinct (name, kind, unit) entries with a series in `range`, ascending, at most `limit`,
    /// each with its number of distinct series.
    pub fn metric_names(
        &self,
        range: Range<u64>,
        limit: usize,
        cancelled: impl Fn() -> bool,
    ) -> Result<Vec<telemetry::MetricName>, Error> {
        if range.start >= range.end || limit == 0 {
            return Ok(Vec::new());
        }
        let deadline = Deadline::new(self.statement_deadline);
        // Held for the whole merge so a day file cannot be dropped under the open statements.
        let _guard = lock(&self.files);
        let mut conns = Vec::new();
        for day_index in range.start / NANOS_PER_DAY..=(range.end - 1) / NANOS_PER_DAY {
            if let Some(conn) = self.open_metrics_day(day_index, &deadline)? {
                conn.pragma_update(None, "cache_size", -256)?;
                conns.push(conn);
            }
        }
        let mut selects = conns
            .iter()
            .map(|conn| {
                conn.prepare(
                    "SELECT name, kind, monotonic, unit, id FROM series
                     ORDER BY name, kind, monotonic, unit, id",
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut streams = selects
            .iter_mut()
            .map(|select| select.query([]))
            .collect::<Result<Vec<_>, _>>()?;
        let mut heads = Vec::with_capacity(streams.len());
        for stream in &mut streams {
            heads.push(next_series(stream)?);
        }

        let mut out = Vec::new();
        // Current entry: its key, series count and last id counted.
        let mut current: Option<(SeriesKey, u64, i64)> = None;
        loop {
            if cancelled() {
                return Ok(Vec::new());
            }
            // ponytail: linear scan, at most 32 files; use a BinaryHeap if that grows
            let Some((_, next)) = heads
                .iter()
                .enumerate()
                .filter_map(|(i, head)| head.as_ref().map(|head| (head, i)))
                .min()
            else {
                break;
            };
            let refill = next_series(&mut streams[next])?;
            let Some((name, kind, monotonic, unit, id)) =
                std::mem::replace(&mut heads[next], refill)
            else {
                break;
            };
            let key = (name, kind, monotonic, unit);
            match &mut current {
                Some((open, count, last)) if *open == key => {
                    if *last != id {
                        *count += 1;
                        *last = id;
                    }
                }
                _ => {
                    if let Some(done) = current.replace((key, 1, id)) {
                        out.push(metric_name(done)?);
                        if out.len() == limit {
                            return Ok(out);
                        }
                    }
                }
            }
        }
        if let Some(done) = current {
            out.push(metric_name(done)?);
        }
        Ok(out)
    }

    /// Tags of the metric `name` over `range`, at most `values` values per tag.
    pub fn metric_tags(
        &self,
        name: &str,
        range: Range<u64>,
        values: usize,
        max_bytes: usize,
        cancelled: impl Fn() -> bool,
    ) -> Result<telemetry::MetricTags, Error> {
        if range.start >= range.end {
            return Ok(telemetry::MetricTags::default());
        }
        let deadline = Deadline::new(self.statement_deadline);
        let mut seen = HashSet::new();
        let mut counts: HashMap<(telemetry::TagKind, String), HashMap<Vec<u8>, u64>> =
            HashMap::new();
        let mut bytes = 0usize;
        for day_index in range.start / NANOS_PER_DAY..=(range.end - 1) / NANOS_PER_DAY {
            if cancelled() {
                return Ok(telemetry::MetricTags::default());
            }
            let _guard = lock(&self.files);
            let Some(conn) = self.open_metrics_day(day_index, &deadline)? else {
                continue;
            };
            let mut select = conn.prepare(
                "SELECT id, resource_attributes, attributes FROM series WHERE name = ?1",
            )?;
            let mut rows = select.query(params![name])?;
            while let Some(row) = rows.next()? {
                if cancelled() {
                    return Ok(telemetry::MetricTags::default());
                }
                if !seen.insert(row.get::<_, i64>(0)?) {
                    continue;
                }
                bytes += 16;
                for (kind, column) in [
                    (telemetry::TagKind::Resource, 1),
                    (telemetry::TagKind::Point, 2),
                ] {
                    let blob: Vec<u8> = row.get(column)?;
                    for kv in wire::KeyValueList::decode(blob.as_slice())?.values {
                        let encoded = kv.value.unwrap_or_default().encode_to_vec();
                        let key_len = kv.key.len();
                        let entry = counts.entry((kind, kv.key)).or_default();
                        if let Some(series) = entry.get_mut(&encoded) {
                            *series += 1;
                            continue;
                        }
                        bytes += key_len + encoded.len() + 64;
                        entry.insert(encoded, 1);
                    }
                }
                if bytes > max_bytes {
                    return Err(QueryError::InvalidQuery(
                        "metric has too many series or tag values to list over this range, pick a shorter range",
                    )
                    .into());
                }
            }
        }
        let mut tags = Vec::with_capacity(counts.len());
        for ((kind, key), map) in counts {
            let value_count = map.len() as u64;
            let mut entries: Vec<_> = map.into_iter().collect();
            entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            entries.truncate(values);
            let values = entries
                .into_iter()
                .map(|(encoded, series)| {
                    Ok(telemetry::TagValue {
                        value: any_from_wire(wire::AnyValue::decode(encoded.as_slice())?),
                        series,
                    })
                })
                .collect::<Result<_, Error>>()?;
            tags.push(telemetry::Tag {
                key,
                kind,
                value_count,
                values,
            });
        }
        tags.sort_by(|a, b| {
            b.value_count
                .cmp(&a.value_count)
                .then_with(|| a.key.cmp(&b.key))
                .then_with(|| a.kind.cmp(&b.kind))
        });
        Ok(telemetry::MetricTags {
            series: seen.len() as u64,
            tags,
        })
    }

    /// Records with `time_unix_nano` in `range`, ascending by time.
    pub fn scan(&self, range: Range<u64>) -> Result<Vec<LogRecord>, Error> {
        let _guard = lock(&self.files);
        if range.start >= range.end {
            return Ok(Vec::new());
        }
        let start = i64::try_from(range.start).unwrap_or(i64::MAX);
        let end = i64::try_from(range.end).unwrap_or(i64::MAX);
        let mut out = Vec::new();
        for day_index in range.start / NANOS_PER_DAY..=(range.end - 1) / NANOS_PER_DAY {
            let path = self.path(Signal::Logs, &day_name(day_index));
            if !path.exists() {
                continue;
            }
            let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
            let mut select = conn.prepare(
                "SELECT time, observed, severity_number, severity_text, scope_name, scope_version,
                    body, attributes, resource_attributes, trace_id, span_id, flags
                 FROM logs WHERE time >= ?1 AND time < ?2 ORDER BY time, rowid",
            )?;
            let mut rows = select.query(params![start, end])?;
            while let Some(row) = rows.next()? {
                out.push(read_record(row)?);
            }
        }
        Ok(out)
    }

    /// Matching records newest first, at most `limit`, resuming strictly after `after`.
    pub fn search(
        &self,
        query: &Query,
        limit: usize,
        after: Option<Cursor>,
        budget: Budget,
        cancelled: impl Fn() -> bool,
    ) -> Result<Page, Error> {
        let _guard = lock(&self.files);
        let empty = Page {
            records: Vec::new(),
            cursors: Vec::new(),
            next: None,
        };
        if query.start_unix_nano >= query.end_unix_nano {
            return Ok(empty);
        }
        let last = (query.end_unix_nano - 1).min(i64::MAX as u64);
        let top = after.map_or(last, |cursor| last.min(cursor.time_unix_nano));
        let start = i64::try_from(query.start_unix_nano).unwrap_or(i64::MAX);
        let min_severity = query.min_severity_number.unwrap_or(i32::MIN);
        let (cursor_time, cursor_rowid) = after.map_or((i64::MAX, i64::MAX), |cursor| {
            (
                i64::try_from(cursor.time_unix_nano).unwrap_or(i64::MAX),
                i64::try_from(cursor.sequence).unwrap_or(i64::MAX),
            )
        });

        let mut records = Vec::new();
        let mut cursors = Vec::new();
        let mut last_returned = None;
        let (mut examined_rows, mut examined_bytes, mut kept_bytes) = (0, 0, 0);
        // ponytail: one exists() per day in range; the domain caps the range at 31 days
        for day_index in (query.start_unix_nano / NANOS_PER_DAY..=top / NANOS_PER_DAY).rev() {
            if cancelled() {
                return Ok(empty);
            }
            let path = self.path(Signal::Logs, &day_name(day_index));
            if !path.exists() {
                continue;
            }
            let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            conn.busy_timeout(SEARCH_BUSY_TIMEOUT)?;
            let mut select = conn.prepare(
                "SELECT time, observed, severity_number, severity_text, scope_name, scope_version,
                    body, attributes, resource_attributes, trace_id, span_id, flags, rowid,
                    length(CAST(severity_text AS BLOB)) + length(CAST(scope_name AS BLOB))
                    + length(CAST(scope_version AS BLOB)) + ifnull(length(body), 0)
                    + length(attributes) + length(resource_attributes)
                    + length(trace_id) + length(span_id)
                 FROM logs
                 WHERE time >= ?1 AND time <= ?2 AND severity_number >= ?3
                   AND (time < ?4 OR (time = ?4 AND rowid < ?5))
                 ORDER BY time DESC, rowid DESC",
            )?;
            let mut rows = select.query(params![
                start,
                i64::try_from(last)?,
                min_severity,
                cursor_time,
                cursor_rowid
            ])?;
            while let Some(row) = rows.next()? {
                if cancelled() {
                    return Ok(empty);
                }
                let record = read_record(row)?;
                let keep = query.matches(&record);
                if keep && records.len() == limit {
                    return Ok(Page {
                        records,
                        cursors,
                        next: last_returned,
                    });
                }
                let size = usize::try_from(row.get::<_, i64>(13)?)?;
                let here = Cursor {
                    time_unix_nano: record.time_unix_nano,
                    sequence: u64::try_from(row.get::<_, i64>(12)?)?,
                };
                examined_rows += 1;
                examined_bytes += size;
                if keep {
                    kept_bytes += size;
                    last_returned = Some(here);
                    records.push(record);
                    cursors.push(here);
                }
                if examined_rows >= budget.rows
                    || examined_bytes >= budget.examined_bytes
                    || kept_bytes >= budget.kept_bytes
                {
                    return Ok(Page {
                        records,
                        cursors,
                        next: Some(here),
                    });
                }
            }
        }
        Ok(Page {
            records,
            cursors,
            next: None,
        })
    }

    /// Streams the matching records of every day file into a counter. A cancelled read
    /// returns no groups.
    pub fn count_logs(
        &self,
        query: &LogCountQuery,
        cancelled: impl Fn() -> bool,
    ) -> Result<Vec<LogCount>, Error> {
        let deadline = Deadline::new(self.statement_deadline);
        let filter = &query.query;
        if filter.start_unix_nano >= filter.end_unix_nano {
            return Ok(Vec::new());
        }
        let last = (filter.end_unix_nano - 1).min(i64::MAX as u64);
        let start = i64::try_from(filter.start_unix_nano).unwrap_or(i64::MAX);
        let min_severity = filter.min_severity_number.unwrap_or(i32::MIN);
        let mut counter = LogCounter::new(query.clone());
        for day_index in filter.start_unix_nano / NANOS_PER_DAY..=last / NANOS_PER_DAY {
            if cancelled() {
                return Ok(Vec::new());
            }
            let _guard = lock(&self.files);
            let path = self.path(Signal::Logs, &day_name(day_index));
            if !path.exists() {
                continue;
            }
            let conn = open_read_only(&path, &deadline)?;
            let mut select = conn.prepare(
                "SELECT time, observed, severity_number, severity_text, scope_name, scope_version,
                    body, attributes, resource_attributes, trace_id, span_id, flags
                 FROM logs WHERE time >= ?1 AND time <= ?2 AND severity_number >= ?3",
            )?;
            let mut rows = select.query(params![start, i64::try_from(last)?, min_severity])?;
            while let Some(row) = rows.next()? {
                if cancelled() {
                    return Ok(Vec::new());
                }
                counter.record(&read_record(row)?)?;
            }
        }
        Ok(counter.finish())
    }
    /// Whether a span of `trace_id` at or above `cursor` matches `query`, so an earlier page
    /// already handled the trace. `None` when cancelled.
    fn handled_above(
        &self,
        query: &TraceQuery,
        trace_id: &[u8],
        last: u64,
        cursor: Cursor,
        cancelled: &impl Fn() -> bool,
        work: &mut Work,
    ) -> Result<Option<bool>, Error> {
        let (cursor_time, cursor_rowid) = (
            i64::try_from(cursor.time_unix_nano).unwrap_or(i64::MAX),
            i64::try_from(cursor.sequence).unwrap_or(i64::MAX),
        );
        // The day of a span comes from its start time, so the cursor day is the first to check.
        for day_index in cursor.time_unix_nano / NANOS_PER_DAY..=last / NANOS_PER_DAY {
            if cancelled() {
                return Ok(None);
            }
            let path = self.path(Signal::Traces, &day_name(day_index));
            if !path.exists() {
                continue;
            }
            let conn = open_read_only(&path, &work.deadline)?;
            work.deadline.arm();
            let mut select = conn.prepare(
                "SELECT start_time, end_time, name, resource_attributes,
                    length(CAST(name AS BLOB)) + length(resource_attributes) + length(trace_id),
                    attributes
                 FROM spans
                 WHERE trace_id = ?1 AND start_time <= ?2
                   AND (start_time > ?3 OR (start_time = ?3 AND rowid >= ?4))",
            )?;
            let mut rows = select.query(params![
                trace_id,
                i64::try_from(last)?,
                cursor_time,
                cursor_rowid
            ])?;
            while let Some(row) = {
                work.deadline.arm();
                rows.next()?
            } {
                if cancelled() {
                    return Ok(None);
                }
                work.rows += 1;
                work.bytes += usize::try_from(row.get::<_, i64>(4)?)?;
                let resource = decode_attributes(&row.get::<_, Vec<u8>>(3)?)?;
                let attributes = span_attributes(query, row, 5, work)?;
                if query.matches_span(
                    u64::try_from(row.get::<_, i64>(0)?)?,
                    u64::try_from(row.get::<_, i64>(1)?)?,
                    &row.get::<_, String>(2)?,
                    &resource,
                    &attributes,
                ) {
                    return Ok(Some(true));
                }
            }
        }
        Ok(Some(false))
    }

    /// Traces newest first by their newest matching span, at most `limit`, resuming strictly
    /// after `after`. Summaries count spans of every day, in range or not.
    pub fn search_traces(
        &self,
        query: &TraceQuery,
        limit: usize,
        after: Option<Cursor>,
        budget: Budget,
        cancelled: impl Fn() -> bool,
    ) -> Result<TracePage, Error> {
        let _guard = lock(&self.files);
        let empty = TracePage {
            traces: Vec::new(),
            cursors: Vec::new(),
            next: None,
        };
        if query.start_unix_nano >= query.end_unix_nano {
            return Ok(empty);
        }
        let last = (query.end_unix_nano - 1).min(i64::MAX as u64);
        let top = after.map_or(last, |cursor| last.min(cursor.time_unix_nano));
        let start = i64::try_from(query.start_unix_nano).unwrap_or(i64::MAX);
        let (cursor_time, cursor_rowid) = after.map_or((i64::MAX, i64::MAX), |cursor| {
            (
                i64::try_from(cursor.time_unix_nano).unwrap_or(i64::MAX),
                i64::try_from(cursor.sequence).unwrap_or(i64::MAX),
            )
        });

        let mut traces = Vec::new();
        let mut cursors = Vec::new();
        let mut last_returned = None;
        let mut seen: HashSet<Vec<u8>> = HashSet::new();
        let mut work = Work::new(self.statement_deadline);
        for day_index in (query.start_unix_nano / NANOS_PER_DAY..=top / NANOS_PER_DAY).rev() {
            if cancelled() {
                return Ok(empty);
            }
            let path = self.path(Signal::Traces, &day_name(day_index));
            if !path.exists() {
                continue;
            }
            let conn = open_read_only(&path, &work.deadline)?;
            work.deadline.arm();
            // ponytail: the per-day sort is not cancellable inside the statement and is only
            // bounded by one day file; the upgrade is a start_time index via a new ADR.
            let mut select = conn.prepare(
                "SELECT start_time, rowid, end_time, name, resource_attributes, trace_id,
                    length(CAST(name AS BLOB)) + length(resource_attributes) + length(trace_id),
                    attributes
                 FROM spans
                 WHERE start_time >= ?1 AND start_time <= ?2
                   AND (start_time < ?3 OR (start_time = ?3 AND rowid < ?4))
                 ORDER BY start_time DESC, rowid DESC",
            )?;
            let mut rows = select.query(params![
                start,
                i64::try_from(last)?,
                cursor_time,
                cursor_rowid
            ])?;
            while let Some(row) = {
                work.deadline.arm();
                rows.next()?
            } {
                if cancelled() {
                    return Ok(empty);
                }
                let span_start = u64::try_from(row.get::<_, i64>(0)?)?;
                let here = Cursor {
                    time_unix_nano: span_start,
                    sequence: u64::try_from(row.get::<_, i64>(1)?)?,
                };
                work.rows += 1;
                work.bytes += usize::try_from(row.get::<_, i64>(6)?)?;
                let resource = decode_attributes(&row.get::<_, Vec<u8>>(4)?)?;
                let trace_id = row.get::<_, Vec<u8>>(5)?;
                let attributes = span_attributes(query, row, 7, &mut work)?;
                let candidate = query.matches_span(
                    span_start,
                    u64::try_from(row.get::<_, i64>(2)?)?,
                    &row.get::<_, String>(3)?,
                    &resource,
                    &attributes,
                ) && !seen.contains(&trace_id);
                if candidate {
                    seen.insert(trace_id.clone());
                    let handled = match after {
                        None => false,
                        Some(cursor) => {
                            match self.handled_above(
                                query, &trace_id, last, cursor, &cancelled, &mut work,
                            )? {
                                Some(handled) => handled,
                                None => return Ok(empty),
                            }
                        }
                    };
                    if !handled {
                        let Some(conns) = self.trace_days(&cancelled, &work.deadline)? else {
                            return Ok(empty);
                        };
                        let Some(summary) = summarize(&conns, &trace_id, &cancelled, &mut work)?
                        else {
                            return Ok(empty);
                        };
                        if !query.errors_only || summary.error {
                            if traces.len() == limit {
                                return Ok(TracePage {
                                    traces,
                                    cursors,
                                    next: last_returned,
                                });
                            }
                            last_returned = Some(here);
                            cursors.push(here);
                            traces.push(summary);
                        }
                    }
                }
                // ponytail: one candidate may overshoot the budget by the size of its trace
                if work.rows >= budget.rows || work.bytes >= budget.examined_bytes {
                    return Ok(TracePage {
                        traces,
                        cursors,
                        next: Some(here),
                    });
                }
            }
        }
        Ok(TracePage {
            traces,
            cursors,
            next: None,
        })
    }
}

/// The span attributes, read and charged only when the query filters on them.
fn span_attributes(
    query: &TraceQuery,
    row: &rusqlite::Row<'_>,
    index: usize,
    work: &mut Work,
) -> Result<Vec<KeyValue>, Error> {
    if query.attributes.is_empty() {
        return Ok(Vec::new());
    }
    let blob = row.get::<_, Vec<u8>>(index)?;
    work.bytes += blob.len();
    decode_attributes(&blob)
}

type SeriesKey = (String, i64, bool, String);
type SeriesRow = (String, i64, bool, String, i64);

fn next_series(rows: &mut rusqlite::Rows<'_>) -> Result<Option<SeriesRow>, Error> {
    rows.next()?
        .map(|row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .transpose()
}

fn metric_name(
    ((name, kind, monotonic, unit), series, _): (SeriesKey, u64, i64),
) -> Result<telemetry::MetricName, Error> {
    let kind = match (kind, monotonic) {
        (KIND_GAUGE, _) => telemetry::MetricNameKind::Gauge,
        (KIND_SUM, true) => telemetry::MetricNameKind::Counter,
        (KIND_SUM, false) => telemetry::MetricNameKind::UpDownCounter,
        (KIND_HISTOGRAM, _) => telemetry::MetricNameKind::Histogram,
        (KIND_SUMMARY, _) => telemetry::MetricNameKind::Summary,
        _ => return Err(corrupt("kind")),
    };
    Ok(telemetry::MetricName {
        name,
        kind,
        unit,
        series,
    })
}

fn count_row(rows_read: &mut usize, max_rows: usize) -> Result<(), Error> {
    *rows_read += 1;
    if *rows_read > max_rows {
        return Err(QueryError::InvalidQuery(
            "query reads too many points, narrow the range or the filters",
        )
        .into());
    }
    Ok(())
}

pub(crate) fn kind_from_sql(
    kind: i64,
    monotonic: bool,
    temporality: Temporality,
) -> Result<MetricKind, Error> {
    match kind {
        KIND_GAUGE => Ok(MetricKind::Gauge),
        KIND_SUM => Ok(MetricKind::Sum {
            monotonic,
            temporality,
        }),
        KIND_HISTOGRAM => Ok(MetricKind::Histogram { temporality }),
        KIND_SUMMARY => Ok(MetricKind::Summary),
        _ => Err(corrupt("kind")),
    }
}

/// A row of `SELECT time, start_time, flags, value FROM points`.
fn feed_point(
    aggregator: &mut Aggregator,
    name: &str,
    id: u64,
    kind: MetricKind,
    row: &rusqlite::Row<'_>,
) -> Result<(), Error> {
    let value = read_value(name, kind, row.get::<_, rusqlite::types::Value>(3)?)?;
    aggregator.point(
        id,
        u64::try_from(row.get::<_, i64>(1)?)?,
        u64::try_from(row.get::<_, i64>(0)?)?,
        u32::try_from(row.get::<_, i64>(2)?)?,
        value,
    )?;
    Ok(())
}

/// The time window of the statement being run, shared by every connection of one read.
/// Call `arm` before each statement and each row step.
pub(crate) struct Deadline {
    end: Arc<Mutex<Instant>>,
    limit: Duration,
}

impl Deadline {
    pub(crate) fn new(limit: Duration) -> Self {
        Self {
            end: Arc::new(Mutex::new(Instant::now() + limit)),
            limit,
        }
    }

    fn arm(&self) {
        *self.end.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now() + self.limit;
    }
}

/// Opens a day file read-only. A statement still running when its deadline passes is
/// interrupted and fails with `rusqlite::ErrorCode::OperationInterrupted`.
pub(crate) fn open_read_only(path: &Path, deadline: &Deadline) -> Result<Connection, Error> {
    let mut conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(SEARCH_BUSY_TIMEOUT)?;
    let end = Arc::clone(&deadline.end);
    conn.progress_handler(
        1000,
        Some(move || Instant::now() >= *end.lock().unwrap_or_else(PoisonError::into_inner)),
    )?;
    Ok(conn)
}

/// Rows and stored bytes read so far by one read, and its statement deadline.
struct Work {
    rows: usize,
    bytes: usize,
    deadline: Deadline,
}

impl Work {
    fn new(limit: Duration) -> Self {
        Self {
            rows: 0,
            bytes: 0,
            deadline: Deadline::new(limit),
        }
    }
}

/// Exact summary of a trace over every day file, `None` if it has no span or the read was
/// cancelled. Incomplete without a root, or when a span's parent is in no day file.
fn summarize(
    conns: &[Connection],
    trace_id: &[u8],
    cancelled: &impl Fn() -> bool,
    work: &mut Work,
) -> Result<Option<TraceSummary>, Error> {
    let (mut span_count, mut error) = (0u64, false);
    let (mut first, mut last) = (i64::MAX, 0i64);
    let mut root: Option<(i64, TraceRoot)> = None;
    let mut ids = HashSet::new();
    let mut parents = Vec::new();
    for conn in conns {
        if cancelled() {
            return Ok(None);
        }
        work.deadline.arm();
        let (count, min, max, failed) = conn.query_row(
            "SELECT count(*), min(start_time), max(end_time), ifnull(max(status_code = 2), 0)
             FROM spans WHERE trace_id = ?1",
            params![trace_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        )?;
        let (Some(min), Some(max)) = (min, max) else {
            continue;
        };
        span_count += u64::try_from(count)?;
        work.rows += usize::try_from(count)?;
        first = first.min(min);
        last = last.max(max);
        error |= failed != 0;

        if cancelled() {
            return Ok(None);
        }
        work.deadline.arm();
        let found = conn.query_row(
            &format!(
                "SELECT start_time, name, resource_attributes FROM spans
                 WHERE trace_id = ?1 AND {IS_ROOT} ORDER BY start_time, rowid LIMIT 1"
            ),
            params![trace_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            },
        );
        match found {
            Ok((start, name, resource)) => {
                work.rows += 1;
                work.bytes += resource.len();
                if root.as_ref().is_none_or(|(best, _)| start < *best) {
                    let service = decode_attributes(&resource)?.into_iter().find_map(|kv| {
                        match (kv.key.as_str(), kv.value) {
                            ("service.name", Some(AnyValue::String(service))) => Some(service),
                            _ => None,
                        }
                    });
                    root = Some((start, TraceRoot { service, name }));
                }
            }
            Err(rusqlite::Error::QueryReturnedNoRows) => {}
            Err(err) => return Err(err.into()),
        }

        work.deadline.arm();
        let mut select = conn.prepare(&format!(
            "SELECT span_id, parent_span_id, {IS_ROOT} FROM spans WHERE trace_id = ?1"
        ))?;
        let mut rows = select.query(params![trace_id])?;
        while let Some(row) = {
            work.deadline.arm();
            rows.next()?
        } {
            if cancelled() {
                return Ok(None);
            }
            let id = row.get::<_, Vec<u8>>(0)?;
            let parent = row.get::<_, Vec<u8>>(1)?;
            work.rows += 1;
            work.bytes += id.len() + parent.len();
            ids.insert(id);
            if !row.get::<_, bool>(2)? {
                parents.push(parent);
            }
        }
    }
    if span_count == 0 {
        return Ok(None);
    }
    let orphan = parents.iter().any(|parent| !ids.contains(parent));
    Ok(Some(TraceSummary {
        trace_id: trace_id.to_vec(),
        start_unix_nano: u64::try_from(first)?,
        duration_nanos: u64::try_from(last.saturating_sub(first).max(0))?,
        span_count,
        error,
        incomplete: root.is_none() || orphan,
        root: root.map(|(_, root)| root),
    }))
}
