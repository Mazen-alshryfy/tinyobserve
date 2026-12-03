//! Telemetry domain types, storage traits and the ingest, search, retention and disk cap logic.
//! Storage adapters implement the store traits; this crate holds no I/O of its own.

#![warn(missing_docs)]

mod dashboard;
pub use dashboard::*;
mod metrics;
pub use metrics::*;
mod query;
pub use query::*;
mod disk;
pub use disk::*;
mod retention;
pub use retention::*;
mod self_metrics;
pub use self_metrics::*;
mod tokens;
pub use tokens::*;
mod traces;
pub use traces::*;

use serde::{Deserialize, Serialize};
use std::num::TryFromIntError;
use std::ops::RangeInclusive;
use std::sync::Arc;

/// `SQLite` integers are signed, so a nanosecond timestamp above `i64::MAX` is an error.
pub fn nanos_to_sql(nanos: u64) -> Result<i64, TryFromIntError> {
    i64::try_from(nanos)
}

/// The inverse of [`nanos_to_sql`]: a negative stored value is an error.
pub fn nanos_from_sql(stored: i64) -> Result<u64, TryFromIntError> {
    u64::try_from(stored)
}

/// Kind of telemetry; each has its own storage partitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Signal {
    /// Log records.
    Logs,
    /// Metric points.
    Metrics,
    /// Trace spans.
    Traces,
}

impl Signal {
    /// Every signal, for iterating over all of them.
    pub const ALL: [Self; 3] = [Self::Logs, Self::Metrics, Self::Traces];

    /// Lowercase name, also used as the storage directory name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Logs => "logs",
            Self::Metrics => "metrics",
            Self::Traces => "traces",
        }
    }
}

/// A dynamically typed attribute or body value, as in OTLP `AnyValue`.
#[derive(Debug, Clone, PartialEq)]
pub enum AnyValue {
    /// Present but carries no value.
    Empty,
    /// UTF-8 text.
    String(String),
    /// Boolean.
    Bool(bool),
    /// Signed 64-bit integer.
    Int(i64),
    /// 64-bit float.
    Double(f64),
    /// Ordered list of values.
    Array(Vec<Self>),
    /// Nested map as ordered key-value pairs.
    KeyValueList(Vec<KeyValue>),
    /// Raw bytes.
    Bytes(Vec<u8>),
}

/// A config attribute value: a boolean, number or string.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Scalar {
    /// Boolean.
    Bool(bool),
    /// Signed 64-bit integer.
    Int(i64),
    /// 64-bit float.
    Double(f64),
    /// UTF-8 text.
    String(String),
}

/// `None` is an absent value, `Some(AnyValue::Empty)` a present but empty one.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyValue {
    /// Attribute name.
    pub key: String,
    /// Attribute value.
    pub value: Option<AnyValue>,
}

/// One log record with its resource and scope context.
#[derive(Debug, Clone, PartialEq)]
pub struct LogRecord {
    /// Event time in Unix nanoseconds. `Ingest::logs` falls back to the observed time, then to the receipt time, when zero.
    pub time_unix_nano: u64,
    /// Time the collector observed the record, in Unix nanoseconds.
    pub observed_time_unix_nano: u64,
    /// OTLP severity number, 0 when unspecified.
    pub severity_number: i32,
    /// The source's own severity label.
    pub severity_text: String,
    /// Message payload, if any.
    pub body: Option<AnyValue>,
    /// Record attributes.
    pub attributes: Vec<KeyValue>,
    /// Attributes of the emitting resource, shared by every record of one request.
    pub resource_attributes: Arc<[KeyValue]>,
    /// Name of the instrumentation scope.
    pub scope_name: Arc<str>,
    /// Version of the instrumentation scope.
    pub scope_version: Arc<str>,
    /// Id of the trace the record belongs to, empty when none.
    pub trace_id: Vec<u8>,
    /// Id of the span the record belongs to, empty when none.
    pub span_id: Vec<u8>,
    /// OTLP log record flags.
    pub flags: u32,
}

/// Whether a metric point reports a change or a running total.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Temporality {
    /// Not set by the sender.
    Unspecified,
    /// The value is the change since the previous point.
    Delta,
    /// The value is the total since `start_time_unix_nano`.
    Cumulative,
}

/// A numeric sample, integer or floating point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Number {
    /// Signed 64-bit integer sample.
    Int(i64),
    /// 64-bit float sample.
    Double(f64),
}

/// An explicit-bucket histogram distribution.
#[derive(Debug, Clone, PartialEq)]
pub struct Histogram {
    /// Number of recorded values.
    pub count: u64,
    /// Sum of recorded values, if reported.
    pub sum: Option<f64>,
    /// Smallest recorded value, if reported.
    pub min: Option<f64>,
    /// Largest recorded value, if reported.
    pub max: Option<f64>,
    /// Observations per bucket, one more than `explicit_bounds` for the final overflow bucket.
    pub bucket_counts: Vec<u64>,
    /// Upper bucket bounds, finite and strictly ascending.
    pub explicit_bounds: Vec<f64>,
}

/// A summary of recorded values; `count` and `sum` are cumulative (OTLP summaries have no temporality).
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    /// Number of recorded values.
    pub count: u64,
    /// Sum of recorded values.
    pub sum: f64,
    /// `(quantile, value)` pairs as sent.
    pub quantiles: Vec<(f64, f64)>,
}

/// Payload of a metric point; the variant sets the metric kind.
#[derive(Debug, Clone, PartialEq)]
pub enum PointValue {
    /// Instantaneous value.
    Gauge(Number),
    /// Value that accumulates over time, like a counter.
    Sum {
        /// The sample.
        value: Number,
        /// Whether the sum only ever increases.
        monotonic: bool,
        /// Whether `value` is a change or a running total.
        temporality: Temporality,
    },
    /// Distribution of recorded values.
    Histogram {
        /// The distribution.
        histogram: Histogram,
        /// Whether the buckets cover a change or a running total.
        temporality: Temporality,
    },
    /// Summary with client-side quantiles.
    Summary(Summary),
}

/// One metric data point with the identity of its series.
#[derive(Debug, Clone, PartialEq)]
pub struct Point {
    /// Metric name.
    pub name: Arc<str>,
    /// Unit of the values, as sent.
    pub unit: Arc<str>,
    /// Attributes of the emitting resource.
    pub resource_attributes: Arc<[KeyValue]>,
    /// Point attributes; with the name and resource they identify the series.
    pub attributes: Vec<KeyValue>,
    /// Start of the reporting window in Unix nanoseconds.
    pub start_time_unix_nano: u64,
    /// Sample time in Unix nanoseconds. `Ingest::metrics` sets it to the receipt time when zero.
    pub time_unix_nano: u64,
    /// OTLP data point flags.
    pub flags: u32,
    /// Sample payload.
    pub value: PointValue,
}

/// A timestamped annotation inside a span.
#[derive(Debug, Clone, PartialEq)]
pub struct SpanEvent {
    /// Event time in Unix nanoseconds.
    pub time_unix_nano: u64,
    /// Event name.
    pub name: String,
    /// Event attributes.
    pub attributes: Vec<KeyValue>,
}

/// A reference from a span to another span, possibly in another trace.
#[derive(Debug, Clone, PartialEq)]
pub struct SpanLink {
    /// Id of the linked trace.
    pub trace_id: Vec<u8>,
    /// Id of the linked span.
    pub span_id: Vec<u8>,
    /// W3C trace state of the linked span.
    pub trace_state: String,
    /// Link attributes.
    pub attributes: Vec<KeyValue>,
    /// OTLP span flags of the linked span.
    pub flags: u32,
}

/// One span of a trace with its resource and scope context.
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    /// Id of the trace the span belongs to.
    pub trace_id: Vec<u8>,
    /// Id of the span.
    pub span_id: Vec<u8>,
    /// Id of the parent span, empty or all zero bytes for a root span.
    pub parent_span_id: Vec<u8>,
    /// W3C trace state.
    pub trace_state: String,
    /// OTLP span flags.
    pub flags: u32,
    /// Span name.
    pub name: String,
    /// OTLP span kind number.
    pub kind: i32,
    /// Start in Unix nanoseconds. `Ingest::traces` falls back to the end time, then to the receipt time, when zero.
    pub start_time_unix_nano: u64,
    /// End in Unix nanoseconds.
    pub end_time_unix_nano: u64,
    /// Span attributes.
    pub attributes: Vec<KeyValue>,
    /// Events recorded during the span.
    pub events: Vec<SpanEvent>,
    /// Links to other spans.
    pub links: Vec<SpanLink>,
    /// OTLP status code number.
    pub status_code: i32,
    /// Human-readable status description.
    pub status_message: String,
    /// Attributes of the emitting resource.
    pub resource_attributes: Arc<[KeyValue]>,
    /// Name of the instrumentation scope.
    pub scope_name: Arc<str>,
    /// Version of the instrumentation scope.
    pub scope_version: Arc<str>,
}

/// Why a write was refused or failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The store cannot be reached, for example because its writer stopped.
    #[error("storage is not available")]
    StorageUnavailable,
    /// The store failed to commit the write.
    #[error("write failed: {0}")]
    WriteFailed(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The disk gate is full, so new data is refused.
    #[error("disk is above its cap")]
    DiskFull,
}

/// Storage for log records.
pub trait LogStore: Send + Sync {
    /// Resolves only after the records are committed.
    fn append(&self, records: Vec<LogRecord>) -> impl Future<Output = Result<(), Error>> + Send;

    /// Matching records newest first, at most `limit`, resuming strictly after `after`.
    fn scan(
        &self,
        query: Query,
        limit: usize,
        after: Option<Cursor>,
    ) -> impl Future<Output = Result<Page, QueryError>> + Send;

    /// Counts the records matching the query, grouped by its `by` keys.
    fn count(
        &self,
        query: LogCountQuery,
    ) -> impl Future<Output = Result<Vec<LogCount>, QueryError>> + Send;
}

/// Storage for metric points.
pub trait MetricStore: Send + Sync {
    /// Resolves only after the points are committed.
    fn append(&self, points: Vec<Point>) -> impl Future<Output = Result<(), Error>> + Send;

    /// Aggregates the points matching the query into groups over time.
    fn aggregate(
        &self,
        query: MetricQuery,
    ) -> impl Future<Output = Result<MetricResult, QueryError>> + Send;

    /// Distinct (name, kind, unit) entries with a series in the range, ascending, at most `limit`,
    /// each with its distinct Series count.
    fn names(
        &self,
        start_unix_nano: u64,
        end_unix_nano: u64,
        limit: usize,
    ) -> impl Future<Output = Result<Vec<MetricName>, QueryError>> + Send;

    /// Series count and tag keys with their most common values for one metric in the range.
    fn tags(
        &self,
        name: String,
        start_unix_nano: u64,
        end_unix_nano: u64,
    ) -> impl Future<Output = Result<MetricTags, QueryError>> + Send;
}

/// Storage for trace spans.
pub trait TraceStore: Send + Sync {
    /// Resolves only after the spans are committed.
    fn append(&self, spans: Vec<Span>) -> impl Future<Output = Result<(), Error>> + Send;

    /// Traces newest first, at most `limit`, resuming strictly after `after`.
    fn search_traces(
        &self,
        query: TraceQuery,
        limit: usize,
        after: Option<Cursor>,
    ) -> impl Future<Output = Result<TracePage, QueryError>> + Send;

    /// The trace with this id, or `None` when no span has it.
    fn trace(
        &self,
        trace_id: Vec<u8>,
    ) -> impl Future<Output = Result<Option<Trace>, QueryError>> + Send;
}

/// Storage organized in partitions that retention can drop.
pub trait PartitionStore: Send + Sync {
    /// Drops every partition of `signal` entirely before `cutoff_unix_nano`; partitions at or
    /// after it are kept whole. `now_unix_nano` lets the adapter ignore future-dated partitions.
    fn drop_partitions_before(
        &self,
        signal: Signal,
        cutoff_unix_nano: u64,
        now_unix_nano: u64,
    ) -> impl Future<Output = Result<(), Error>> + Send;

    /// Drops every signal's files of the oldest day before today. Never drops today. Returns false
    /// when none is left, or when it is the newest stored day and more than 1 day behind today.
    fn drop_oldest_day(
        &self,
        now_unix_nano: u64,
    ) -> impl Future<Output = Result<bool, Error>> + Send;
}

/// How far past the receipt time a record's timestamp may be, 1 hour.
const MAX_AHEAD_NANOS: u64 = 3_600_000_000_000;

/// Entry point for writes: fixes up timestamps, sets aside records outside the retention window,
/// then appends to the store unless the disk gate is full.
pub struct Ingest<S> {
    store: S,
    gate: DiskGate,
    retention: Config,
    counts: Arc<IngestCounts>,
}

impl<S> Ingest<S> {
    /// Wraps `store`; every write is refused while `gate` is full. `retention` sets how old a
    /// record may be.
    pub fn new(store: S, gate: DiskGate, retention: Config) -> Self {
        Self {
            store,
            gate,
            retention,
            counts: Arc::default(),
        }
    }

    /// Handle on the counters of refused batches and set-aside records, shared with [`SelfMetrics`].
    pub fn counts(&self) -> Arc<IngestCounts> {
        Arc::clone(&self.counts)
    }

    /// Times a record may have: from the retention cutoff to 1 hour after receipt, and within `i64`.
    fn window(&self, signal: Signal, received_unix_nano: u64) -> RangeInclusive<u64> {
        self.retention.cutoff(signal, received_unix_nano)
            ..=received_unix_nano
                .saturating_add(MAX_AHEAD_NANOS)
                .min(i64::MAX as u64)
    }

    /// Refuses with `Error::DiskFull`, counted, while the gate is full, so a caller can skip reading a Batch.
    pub fn refuse_if_full(&self) -> Result<(), Error> {
        if self.gate.is_full() {
            self.counts.refused(&Error::DiskFull);
            return Err(Error::DiskFull);
        }
        Ok(())
    }
}

impl<S: MetricStore> Ingest<S> {
    /// Fills a zero point time with `received_unix_nano`, sets aside points outside the retention
    /// window or with a time above `i64::MAX`, then appends. Returns how many points were set
    /// aside as out of window. Empty input is a no-op.
    /// `set_aside` is the number of points the caller dropped before this call; it is counted
    /// only when the batch is accepted.
    pub async fn metrics(
        &self,
        points: Vec<Point>,
        set_aside: u64,
        received_unix_nano: u64,
    ) -> Result<u64, Error> {
        let result = self.append_metrics(points, received_unix_nano).await;
        match &result {
            Ok(out) => {
                self.counts
                    .set_aside(SetAside::UnsupportedPointKind, set_aside);
                self.counts.set_aside(SetAside::OutOfWindow, *out);
            }
            Err(err) => self.counts.refused(err),
        }
        result
    }

    async fn append_metrics(
        &self,
        mut points: Vec<Point>,
        received_unix_nano: u64,
    ) -> Result<u64, Error> {
        if points.is_empty() {
            return Ok(0);
        }
        if self.gate.is_full() {
            return Err(Error::DiskFull);
        }
        for point in &mut points {
            if point.time_unix_nano == 0 {
                point.time_unix_nano = received_unix_nano;
            }
        }
        let window = self.window(Signal::Metrics, received_unix_nano);
        let before = points.len();
        points.retain(|point| {
            window.contains(&point.time_unix_nano)
                && i64::try_from(point.start_time_unix_nano).is_ok()
        });
        let out = (before - points.len()) as u64;
        if points.is_empty() {
            return Ok(out);
        }
        self.store.append(points).await?;
        Ok(out)
    }
}

impl<S: TraceStore> Ingest<S> {
    /// Fills a zero start time from the end time, then `received_unix_nano`, sets aside spans
    /// whose start is outside the retention window or whose times are above `i64::MAX`, then
    /// appends. Returns how many spans were set aside as out of window. Empty input is a no-op.
    /// `set_aside` is the number of spans the caller dropped before this call; it is counted
    /// only when the batch is accepted.
    pub async fn traces(
        &self,
        spans: Vec<Span>,
        set_aside: u64,
        received_unix_nano: u64,
    ) -> Result<u64, Error> {
        let result = self.append_traces(spans, received_unix_nano).await;
        match &result {
            Ok(out) => {
                self.counts.set_aside(SetAside::InvalidSpanId, set_aside);
                self.counts.set_aside(SetAside::OutOfWindow, *out);
            }
            Err(err) => self.counts.refused(err),
        }
        result
    }

    async fn append_traces(
        &self,
        mut spans: Vec<Span>,
        received_unix_nano: u64,
    ) -> Result<u64, Error> {
        if spans.is_empty() {
            return Ok(0);
        }
        if self.gate.is_full() {
            return Err(Error::DiskFull);
        }
        for span in &mut spans {
            if span.start_time_unix_nano == 0 {
                span.start_time_unix_nano = if span.end_time_unix_nano != 0 {
                    span.end_time_unix_nano
                } else {
                    received_unix_nano
                };
            }
        }
        let window = self.window(Signal::Traces, received_unix_nano);
        let before = spans.len();
        spans.retain(|span| {
            window.contains(&span.start_time_unix_nano)
                && i64::try_from(span.end_time_unix_nano).is_ok()
        });
        let out = (before - spans.len()) as u64;
        if spans.is_empty() {
            return Ok(out);
        }
        self.store.append(spans).await?;
        Ok(out)
    }
}

impl<S: LogStore> Ingest<S> {
    /// Fills a zero time from the observed time, then `received_unix_nano`, sets aside records
    /// outside the retention window or with an observed time above `i64::MAX`, then appends. Returns how many records were set aside.
    /// Empty input is a no-op.
    pub async fn logs(
        &self,
        records: Vec<LogRecord>,
        received_unix_nano: u64,
    ) -> Result<u64, Error> {
        let result = self.append_logs(records, received_unix_nano).await;
        match &result {
            Ok(out) => self.counts.set_aside(SetAside::OutOfWindow, *out),
            Err(err) => self.counts.refused(err),
        }
        result
    }

    async fn append_logs(
        &self,
        mut records: Vec<LogRecord>,
        received_unix_nano: u64,
    ) -> Result<u64, Error> {
        if records.is_empty() {
            return Ok(0);
        }
        if self.gate.is_full() {
            return Err(Error::DiskFull);
        }
        for record in &mut records {
            record.time_unix_nano = [record.time_unix_nano, record.observed_time_unix_nano]
                .into_iter()
                .find(|time| *time != 0)
                .unwrap_or(received_unix_nano);
        }
        let window = self.window(Signal::Logs, received_unix_nano);
        let before = records.len();
        records.retain(|record| {
            window.contains(&record.time_unix_nano)
                && i64::try_from(record.observed_time_unix_nano).is_ok()
        });
        let out = (before - records.len()) as u64;
        if records.is_empty() {
            return Ok(out);
        }
        self.store.append(records).await?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::task::{Context, Poll, Waker};

    use super::*;

    #[test]
    fn nanos_convert_at_the_boundaries() {
        assert_eq!(nanos_to_sql(0), Ok(0));
        assert_eq!(nanos_to_sql(i64::MAX.cast_unsigned()), Ok(i64::MAX));
        assert!(nanos_to_sql(i64::MAX.cast_unsigned() + 1).is_err());
        assert_eq!(nanos_from_sql(0), Ok(0));
        assert!(nanos_from_sql(-1).is_err());
        assert_eq!(
            nanos_from_sql(nanos_to_sql(i64::MAX.cast_unsigned()).unwrap()),
            Ok(i64::MAX.cast_unsigned())
        );
    }

    type Scan = (Query, usize, Option<Cursor>);
    type Scans = Arc<Mutex<Vec<Scan>>>;

    #[derive(Default)]
    struct Fake(Mutex<Vec<LogRecord>>, Scans);

    impl LogStore for Fake {
        fn append(
            &self,
            records: Vec<LogRecord>,
        ) -> impl Future<Output = Result<(), Error>> + Send {
            self.0.lock().unwrap().extend(records);
            std::future::ready(Ok(()))
        }

        fn scan(
            &self,
            query: Query,
            limit: usize,
            after: Option<Cursor>,
        ) -> impl Future<Output = Result<Page, QueryError>> + Send {
            self.1.lock().unwrap().push((query, limit, after));
            std::future::ready(Ok(Page {
                records: Vec::new(),
                cursors: Vec::new(),
                next: None,
            }))
        }

        fn count(
            &self,
            _: LogCountQuery,
        ) -> impl Future<Output = Result<Vec<LogCount>, QueryError>> + Send {
            std::future::ready(Ok(Vec::new()))
        }
    }

    const DAY: u64 = 86_400_000_000_000;

    fn query(start: u64, end: u64) -> Query {
        Query {
            start_unix_nano: start,
            end_unix_nano: end,
            service: None,
            min_severity_number: None,
            attributes: Vec::new(),
            text: None,
        }
    }

    fn search(
        query: Query,
        limit: Option<usize>,
        after: Option<Cursor>,
    ) -> (Result<Page, QueryError>, Vec<Scan>) {
        let scans = Scans::default();
        let search = Search::new(Fake(Mutex::default(), Arc::clone(&scans)));
        let mut future = std::pin::pin!(search.logs(query, limit, after));
        let Poll::Ready(result) = future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        else {
            panic!("search did not finish in one poll");
        };
        let seen = scans.lock().unwrap().clone();
        (result, seen)
    }

    #[test]
    fn default_limit_reaches_the_store() {
        let (result, seen) = search(query(0, 10), None, None);
        result.unwrap();
        assert_eq!(seen[0].1, DEFAULT_LIMIT);
    }

    #[test]
    fn limit_is_clamped() {
        let (_, seen) = search(query(0, 10), Some(5000), None);
        assert_eq!(seen[0].1, MAX_LIMIT);
    }

    #[test]
    fn invalid_queries_never_reach_the_store() {
        let cases = [
            (query(0, 10), Some(0)),
            (query(5, 5), None),
            (query(6, 5), None),
            (query(0, MAX_RANGE_NANOS + 1), None),
        ];
        for (q, limit) in cases {
            let (result, seen) = search(q, limit, None);
            assert!(matches!(result, Err(QueryError::InvalidQuery(_))));
            assert!(seen.is_empty());
        }
    }

    #[test]
    fn range_of_31_days_is_accepted() {
        let (result, _) = search(query(0, MAX_RANGE_NANOS), None, None);
        result.unwrap();
    }

    #[test]
    fn end_is_clamped_to_i64_max() {
        let start = i64::MAX as u64 - DAY;
        let (result, seen) = search(query(start, u64::MAX), None, None);
        result.unwrap();
        assert_eq!(seen[0].0.end_unix_nano, i64::MAX as u64 + 1);
    }

    #[test]
    fn cursor_passes_through() {
        let cursor = Cursor {
            time_unix_nano: 3,
            sequence: 4,
        };
        let (_, seen) = search(query(0, 10), None, Some(cursor));
        assert_eq!(seen[0].2, Some(cursor));
    }

    fn log(time: u64, observed: u64) -> LogRecord {
        LogRecord {
            time_unix_nano: time,
            observed_time_unix_nano: observed,
            severity_number: 0,
            severity_text: String::new(),
            body: None,
            attributes: Vec::new(),
            resource_attributes: Arc::from(Vec::new()),
            scope_name: "".into(),
            scope_version: "".into(),
            trace_id: Vec::new(),
            span_id: Vec::new(),
            flags: 0,
        }
    }

    fn ingest(records: Vec<LogRecord>, received: u64) -> (Result<u64, Error>, Vec<LogRecord>) {
        ingest_with(DiskGate::open(), records, received)
    }

    fn ingest_with(
        gate: DiskGate,
        records: Vec<LogRecord>,
        received: u64,
    ) -> (Result<u64, Error>, Vec<LogRecord>) {
        let ingest = Ingest::new(Fake::default(), gate, Config::default());
        let result = {
            let mut future = std::pin::pin!(ingest.logs(records, received));
            let Poll::Ready(result) = future
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
            else {
                panic!("ingest did not finish in one poll");
            };
            result
        };
        (result, ingest.store.0.into_inner().unwrap())
    }

    #[test]
    fn event_time_wins() {
        let (result, stored) = ingest(vec![log(5, 6)], 9);
        result.unwrap();
        assert_eq!(stored[0].time_unix_nano, 5);
        assert_eq!(stored[0].observed_time_unix_nano, 6);
    }

    #[test]
    fn observed_time_is_the_fallback() {
        let (result, stored) = ingest(vec![log(0, 6)], 9);
        result.unwrap();
        assert_eq!(stored[0].time_unix_nano, 6);
    }

    #[test]
    fn received_time_is_the_last_fallback() {
        let (result, stored) = ingest(vec![log(0, 0)], 9);
        result.unwrap();
        assert_eq!(stored[0].time_unix_nano, 9);
        assert_eq!(stored[0].observed_time_unix_nano, 0);
    }

    #[test]
    fn timestamp_above_i64_max_is_set_aside() {
        let (result, stored) = ingest(vec![log(1, 0), log(i64::MAX as u64 + 1, 0)], 9);
        assert_eq!(result.unwrap(), 1);
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].time_unix_nano, 1);
    }

    #[test]
    fn observed_time_above_i64_max_is_set_aside() {
        let (result, stored) = ingest(vec![log(1, 0), log(2, i64::MAX as u64 + 1)], 9);
        assert_eq!(result.unwrap(), 1);
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].time_unix_nano, 1);
    }

    #[test]
    fn empty_batch_skips_the_store() {
        let (result, stored) = ingest(Vec::new(), 9);
        result.unwrap();
        assert!(stored.is_empty());
    }

    #[test]
    fn closed_gate_refuses_without_calling_the_store() {
        let (result, stored) = ingest_with(DiskGate::default(), vec![log(1, 0)], 9);
        assert!(matches!(result, Err(Error::DiskFull)));
        assert!(stored.is_empty());
    }

    #[test]
    fn closed_gate_accepts_an_empty_batch() {
        let (result, _) = ingest_with(DiskGate::default(), Vec::new(), 9);
        result.unwrap();
    }

    const HOUR: u64 = 3_600_000_000_000;

    #[test]
    fn log_window_is_the_retention_to_one_hour_ahead() {
        let now = 40 * DAY;
        let records = vec![
            log(1, 0),
            log(now - 7 * DAY - 1, 0),
            log(now - 7 * DAY, 0),
            log(now, 0),
            log(now + HOUR, 0),
            log(now + HOUR + 1, 0),
        ];
        let (result, stored) = ingest(records, now);
        assert_eq!(result.unwrap(), 3);
        let times: Vec<u64> = stored.iter().map(|r| r.time_unix_nano).collect();
        assert_eq!(times, [now - 7 * DAY, now, now + HOUR]);
    }

    #[test]
    fn window_never_passes_i64_max() {
        let now = i64::MAX as u64;
        let (result, stored) = ingest(vec![log(now, 0), log(now + 1, 0)], now);
        assert_eq!(result.unwrap(), 1);
        assert_eq!(stored.len(), 1);
        let (result, stored) = ingest(vec![log(5, 0)], u64::MAX);
        assert_eq!(result.unwrap(), 1);
        assert!(stored.is_empty());
    }

    #[test]
    fn retention_window_is_per_signal() {
        let now = 40 * DAY;
        let old = now - 8 * DAY;
        let (result, stored) = ingest(vec![log(old, 0)], now);
        assert_eq!(result.unwrap(), 1);
        assert!(stored.is_empty());
        let (result, stored) = ingest_spans(DiskGate::open(), vec![span(old, old)], now);
        assert_eq!(result.unwrap(), 1);
        assert!(stored.is_empty());
        let (result, stored) = ingest_points(DiskGate::open(), vec![point(old, 0)], now);
        assert_eq!(result.unwrap(), 0);
        assert_eq!(stored.len(), 1);
    }

    #[derive(Default)]
    struct MetricFake(Mutex<Vec<Point>>);

    impl MetricStore for MetricFake {
        fn append(&self, points: Vec<Point>) -> impl Future<Output = Result<(), Error>> + Send {
            self.0.lock().unwrap().extend(points);
            std::future::ready(Ok(()))
        }

        fn aggregate(
            &self,
            _: MetricQuery,
        ) -> impl Future<Output = Result<MetricResult, QueryError>> + Send {
            std::future::ready(Err(QueryError::StorageUnavailable))
        }

        fn names(
            &self,
            _: u64,
            _: u64,
            _: usize,
        ) -> impl Future<Output = Result<Vec<MetricName>, QueryError>> + Send {
            std::future::ready(Err(QueryError::StorageUnavailable))
        }

        fn tags(
            &self,
            _: String,
            _: u64,
            _: u64,
        ) -> impl Future<Output = Result<MetricTags, QueryError>> + Send {
            std::future::ready(Err(QueryError::StorageUnavailable))
        }
    }

    #[derive(Default)]
    struct MetricSearchFake {
        queries: Arc<Mutex<Vec<MetricQuery>>>,
        names: Arc<Mutex<Vec<(u64, u64, usize)>>>,
        tags: Arc<Mutex<Vec<(String, u64, u64)>>>,
        name_count: usize,
    }

    impl MetricStore for MetricSearchFake {
        fn append(&self, _: Vec<Point>) -> impl Future<Output = Result<(), Error>> + Send {
            std::future::ready(Ok(()))
        }

        fn aggregate(
            &self,
            query: MetricQuery,
        ) -> impl Future<Output = Result<MetricResult, QueryError>> + Send {
            self.queries.lock().unwrap().push(query);
            std::future::ready(Ok(MetricResult {
                timestamps_unix_nano: Vec::new(),
                groups: Vec::new(),
            }))
        }

        fn names(
            &self,
            start: u64,
            end: u64,
            limit: usize,
        ) -> impl Future<Output = Result<Vec<MetricName>, QueryError>> + Send {
            self.names.lock().unwrap().push((start, end, limit));
            std::future::ready(Ok((0..self.name_count)
                .map(|i| MetricName {
                    name: format!("m{i}"),
                    kind: MetricNameKind::Gauge,
                    unit: String::new(),
                    series: 1,
                })
                .collect()))
        }

        fn tags(
            &self,
            name: String,
            start: u64,
            end: u64,
        ) -> impl Future<Output = Result<MetricTags, QueryError>> + Send {
            self.tags.lock().unwrap().push((name, start, end));
            std::future::ready(Ok(MetricTags::default()))
        }
    }

    fn poll_ready<T>(future: impl Future<Output = T>) -> T {
        let mut future = std::pin::pin!(future);
        let Poll::Ready(result) = future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        else {
            panic!("future did not finish in one poll");
        };
        result
    }

    fn metric_query() -> MetricQuery {
        MetricQuery {
            name: "m".into(),
            start_unix_nano: 0,
            end_unix_nano: 1000,
            step_nanos: 10,
            attributes: Vec::new(),
            by: Vec::new(),
            aggregation: Aggregation::Sum,
        }
    }

    fn log_count_query() -> LogCountQuery {
        LogCountQuery {
            query: Query {
                start_unix_nano: 0,
                end_unix_nano: 1000,
                service: None,
                min_severity_number: None,
                attributes: Vec::new(),
                text: None,
            },
            by: Vec::new(),
        }
    }

    fn log_counts(query: LogCountQuery) -> Result<Vec<LogCount>, QueryError> {
        let fake = Fake(Mutex::default(), Scans::default());
        poll_ready(Search::new(fake).log_counts(query))
    }

    #[test]
    fn log_counts_reject_a_bad_range_and_repeated_by_keys() {
        assert!(log_counts(log_count_query()).is_ok());
        let mut empty = log_count_query();
        empty.query.end_unix_nano = 0;
        assert!(matches!(
            log_counts(empty),
            Err(QueryError::InvalidQuery(_))
        ));
        let mut long = log_count_query();
        long.query.end_unix_nano = MAX_RANGE_NANOS + 1;
        assert!(matches!(log_counts(long), Err(QueryError::InvalidQuery(_))));
        let mut repeated = log_count_query();
        repeated.by = vec!["a".into(), "b".into(), "a".into()];
        assert!(matches!(
            log_counts(repeated),
            Err(QueryError::InvalidQuery("by labels must be distinct"))
        ));
    }

    /// The error, or the query the store received.
    fn metrics_search(query: MetricQuery) -> Result<MetricQuery, QueryError> {
        let fake = MetricSearchFake::default();
        let seen = Arc::clone(&fake.queries);
        poll_ready(Search::new(fake).metrics(query))?;
        let query = seen.lock().unwrap().pop().unwrap();
        Ok(query)
    }

    fn never_reaches_the_store(query: MetricQuery) {
        let fake = MetricSearchFake::default();
        let seen = Arc::clone(&fake.queries);
        let result = poll_ready(Search::new(fake).metrics(query));
        assert!(matches!(result, Err(QueryError::InvalidQuery(_))));
        assert!(seen.lock().unwrap().is_empty());
    }

    #[test]
    fn invalid_metric_queries_never_reach_the_store() {
        never_reaches_the_store(MetricQuery {
            name: String::new(),
            ..metric_query()
        });
        never_reaches_the_store(MetricQuery {
            step_nanos: 0,
            ..metric_query()
        });
        never_reaches_the_store(MetricQuery {
            start_unix_nano: 10,
            end_unix_nano: 10,
            ..metric_query()
        });
        never_reaches_the_store(MetricQuery {
            end_unix_nano: MAX_RANGE_NANOS + 1,
            ..metric_query()
        });
        never_reaches_the_store(MetricQuery {
            end_unix_nano: 10 * (MAX_STEPS + 1),
            ..metric_query()
        });
        never_reaches_the_store(MetricQuery {
            by: vec!["a".into(), "b".into(), "a".into()],
            ..metric_query()
        });
        never_reaches_the_store(MetricQuery {
            start_unix_nano: i64::MAX as u64 + 1,
            end_unix_nano: u64::MAX,
            ..metric_query()
        });
    }

    #[test]
    fn metric_end_beyond_i64_max_is_clamped() {
        let seen = metrics_search(MetricQuery {
            start_unix_nano: i64::MAX as u64 - 5,
            end_unix_nano: u64::MAX,
            step_nanos: 1,
            ..metric_query()
        })
        .unwrap();
        assert_eq!(seen.end_unix_nano, i64::MAX as u64 + 1);
    }

    #[test]
    fn exactly_max_steps_is_accepted() {
        let seen = metrics_search(MetricQuery {
            end_unix_nano: 10 * MAX_STEPS,
            ..metric_query()
        })
        .unwrap();
        assert_eq!(seen.steps().unwrap(), MAX_STEPS);
    }

    type NameCalls = Vec<(u64, u64, usize)>;

    fn names_search(
        name_count: usize,
        start: u64,
        end: u64,
    ) -> (Result<MetricNames, QueryError>, NameCalls) {
        let fake = MetricSearchFake {
            name_count,
            ..MetricSearchFake::default()
        };
        let seen = Arc::clone(&fake.names);
        let result = poll_ready(Search::new(fake).metric_names(start, end));
        let calls = seen.lock().unwrap().clone();
        (result, calls)
    }

    #[test]
    fn metric_names_ask_for_one_more_than_the_cap() {
        let (result, calls) = names_search(MAX_NAMES + 1, 0, 100);
        let names = result.unwrap();
        assert_eq!(calls, vec![(0, 100, MAX_NAMES + 1)]);
        assert!(names.truncated);
        assert_eq!(names.metrics.len(), MAX_NAMES);
        let (result, _) = names_search(MAX_NAMES, 0, 100);
        assert!(!result.unwrap().truncated);
    }

    #[test]
    fn metric_names_check_the_range() {
        let (result, calls) = names_search(1, 5, 5);
        assert!(result.is_err());
        assert!(calls.is_empty());
    }

    type TagCalls = Vec<(String, u64, u64)>;

    fn tags_search(name: &str, start: u64, end: u64) -> (Result<MetricTags, QueryError>, TagCalls) {
        let fake = MetricSearchFake::default();
        let seen = Arc::clone(&fake.tags);
        let result = poll_ready(Search::new(fake).metric_tags(name.into(), start, end));
        let calls = seen.lock().unwrap().clone();
        (result, calls)
    }

    #[test]
    fn metric_tags_check_the_name_and_the_range() {
        let over = 31 * 24 * 3_600_000_000_000 + 1;
        for (name, start, end) in [("", 0, 100), ("m", 5, 5), ("m", 6, 5), ("m", 0, over)] {
            let (result, calls) = tags_search(name, start, end);
            assert!(result.is_err(), "{name:?} {start} {end}");
            assert!(calls.is_empty());
        }
    }

    #[test]
    fn metric_tags_clamp_an_end_above_i64_max() {
        let start = i64::MAX as u64 - 100;
        let (result, calls) = tags_search("m", start, u64::MAX);
        result.unwrap();
        assert_eq!(calls, vec![("m".to_string(), start, i64::MAX as u64 + 1)]);
    }

    #[test]
    fn metric_tags_ask_the_store_for_the_metric() {
        let (result, calls) = tags_search("m", 1, 100);
        assert_eq!(result.unwrap(), MetricTags::default());
        assert_eq!(calls, vec![("m".to_string(), 1, 100)]);
    }

    fn point(time: u64, start: u64) -> Point {
        Point {
            name: "m".into(),
            unit: "".into(),
            resource_attributes: Arc::from(Vec::new()),
            attributes: Vec::new(),
            start_time_unix_nano: start,
            time_unix_nano: time,
            flags: 0,
            value: PointValue::Gauge(Number::Int(1)),
        }
    }

    fn ingest_points(
        gate: DiskGate,
        points: Vec<Point>,
        received: u64,
    ) -> (Result<u64, Error>, Vec<Point>) {
        let ingest = Ingest::new(MetricFake::default(), gate, Config::default());
        let result = {
            let mut future = std::pin::pin!(ingest.metrics(points, 0, received));
            let Poll::Ready(result) = future
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
            else {
                panic!("ingest did not finish in one poll");
            };
            result
        };
        (result, ingest.store.0.into_inner().unwrap())
    }

    #[test]
    fn point_without_time_gets_the_received_time() {
        let (result, stored) = ingest_points(DiskGate::open(), vec![point(0, 0)], 9);
        result.unwrap();
        assert_eq!(stored[0].time_unix_nano, 9);
        assert_eq!(stored[0].start_time_unix_nano, 0);
    }

    #[test]
    fn point_time_is_kept() {
        let (result, stored) = ingest_points(DiskGate::open(), vec![point(5, 3)], 9);
        result.unwrap();
        assert_eq!(stored[0].time_unix_nano, 5);
        assert_eq!(stored[0].start_time_unix_nano, 3);
    }

    #[test]
    fn point_time_above_i64_max_is_set_aside() {
        let points = vec![point(1, 0), point(i64::MAX as u64 + 1, 0)];
        let (result, stored) = ingest_points(DiskGate::open(), points, 9);
        assert_eq!(result.unwrap(), 1);
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].time_unix_nano, 1);
    }

    #[test]
    fn point_start_time_above_i64_max_is_set_aside() {
        let points = vec![point(1, 0), point(1, i64::MAX as u64 + 1)];
        let (result, stored) = ingest_points(DiskGate::open(), points, 9);
        assert_eq!(result.unwrap(), 1);
        assert_eq!(stored.len(), 1);
    }

    #[test]
    fn empty_points_skip_the_store() {
        let (result, stored) = ingest_points(DiskGate::open(), Vec::new(), 9);
        result.unwrap();
        assert!(stored.is_empty());
    }

    #[test]
    fn closed_gate_refuses_points_without_calling_the_store() {
        let (result, stored) = ingest_points(DiskGate::default(), vec![point(1, 0)], 9);
        assert!(matches!(result, Err(Error::DiskFull)));
        assert!(stored.is_empty());
    }

    #[test]
    fn closed_gate_acknowledges_a_batch_with_no_storable_points_without_touching_storage() {
        let (result, stored) = ingest_points(DiskGate::default(), Vec::new(), 9);
        result.unwrap();
        assert!(stored.is_empty());
    }

    type TraceCall = (TraceQuery, usize, Option<Cursor>);

    #[derive(Default)]
    struct TraceFake {
        spans: Mutex<Vec<Span>>,
        searches: Arc<Mutex<Vec<TraceCall>>>,
        lookups: Arc<Mutex<Vec<Vec<u8>>>>,
        found: Option<Trace>,
    }

    impl TraceStore for TraceFake {
        fn append(&self, spans: Vec<Span>) -> impl Future<Output = Result<(), Error>> + Send {
            self.spans.lock().unwrap().extend(spans);
            std::future::ready(Ok(()))
        }

        fn search_traces(
            &self,
            query: TraceQuery,
            limit: usize,
            after: Option<Cursor>,
        ) -> impl Future<Output = Result<TracePage, QueryError>> + Send {
            self.searches.lock().unwrap().push((query, limit, after));
            std::future::ready(Ok(TracePage {
                traces: Vec::new(),
                cursors: Vec::new(),
                next: None,
            }))
        }

        fn trace(
            &self,
            trace_id: Vec<u8>,
        ) -> impl Future<Output = Result<Option<Trace>, QueryError>> + Send {
            self.lookups.lock().unwrap().push(trace_id);
            std::future::ready(Ok(self.found.clone()))
        }
    }

    fn trace_query() -> TraceQuery {
        TraceQuery {
            start_unix_nano: 0,
            end_unix_nano: 1000,
            service: None,
            operation: None,
            min_duration_nanos: None,
            attributes: Vec::new(),
            errors_only: false,
        }
    }

    /// The error, or the (query, limit, cursor) the store received.
    fn traces_search(
        query: TraceQuery,
        limit: Option<usize>,
        after: Option<Cursor>,
    ) -> Result<TraceCall, QueryError> {
        let fake = TraceFake::default();
        let seen = Arc::clone(&fake.searches);
        poll_ready(Search::new(fake).traces(query, limit, after))?;
        let call = seen.lock().unwrap().pop().unwrap();
        Ok(call)
    }

    #[test]
    fn trace_limit_defaults_and_clamps() {
        let (_, limit, _) = traces_search(trace_query(), None, None).unwrap();
        assert_eq!(limit, DEFAULT_TRACE_LIMIT);
        let (_, limit, _) = traces_search(trace_query(), Some(MAX_TRACE_LIMIT + 1), None).unwrap();
        assert_eq!(limit, MAX_TRACE_LIMIT);
        let (_, limit, _) = traces_search(trace_query(), Some(5), None).unwrap();
        assert_eq!(limit, 5);
    }

    #[test]
    fn invalid_trace_searches_never_reach_the_store() {
        let bad = [
            (trace_query(), Some(0)),
            (
                TraceQuery {
                    start_unix_nano: 10,
                    end_unix_nano: 10,
                    ..trace_query()
                },
                None,
            ),
            (
                TraceQuery {
                    start_unix_nano: 10,
                    end_unix_nano: 5,
                    ..trace_query()
                },
                None,
            ),
            (
                TraceQuery {
                    end_unix_nano: MAX_RANGE_NANOS + 1,
                    ..trace_query()
                },
                None,
            ),
        ];
        for (query, limit) in bad {
            let fake = TraceFake::default();
            let seen = Arc::clone(&fake.searches);
            let result = poll_ready(Search::new(fake).traces(query, limit, None));
            assert!(matches!(result, Err(QueryError::InvalidQuery(_))));
            assert!(seen.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn trace_end_beyond_i64_max_is_clamped_and_cursor_passes_through() {
        let after = Cursor {
            time_unix_nano: 7,
            sequence: 3,
        };
        let (query, _, seen) = traces_search(
            TraceQuery {
                start_unix_nano: i64::MAX as u64 - 5,
                end_unix_nano: u64::MAX,
                ..trace_query()
            },
            None,
            Some(after),
        )
        .unwrap();
        assert_eq!(query.end_unix_nano, i64::MAX as u64 + 1);
        assert_eq!(seen, Some(after));
    }

    #[test]
    fn trace_lookup_validates_the_id_and_maps_none_to_not_found() {
        let fake = TraceFake::default();
        let lookups = Arc::clone(&fake.lookups);
        let search = Search::new(fake);
        let result = poll_ready(search.trace(vec![1; 15]));
        assert!(matches!(result, Err(QueryError::InvalidQuery(_))));
        assert!(lookups.lock().unwrap().is_empty());
        let result = poll_ready(search.trace(vec![1; 16]));
        assert!(matches!(
            result,
            Err(QueryError::NotFound("trace not found"))
        ));
        assert_eq!(*lookups.lock().unwrap(), [vec![1; 16]]);
    }

    #[test]
    fn trace_lookup_returns_the_found_trace() {
        let found = Trace {
            summary: TraceSummary {
                trace_id: vec![1; 16],
                start_unix_nano: 0,
                duration_nanos: 0,
                span_count: 0,
                error: false,
                root: None,
                incomplete: true,
            },
            spans: Vec::new(),
        };
        let fake = TraceFake {
            found: Some(found.clone()),
            ..TraceFake::default()
        };
        assert_eq!(
            poll_ready(Search::new(fake).trace(vec![1; 16])).unwrap(),
            found
        );
    }

    fn span(start: u64, end: u64) -> Span {
        Span {
            trace_id: Vec::new(),
            span_id: Vec::new(),
            parent_span_id: Vec::new(),
            trace_state: String::new(),
            flags: 0,
            name: "s".into(),
            kind: 0,
            start_time_unix_nano: start,
            end_time_unix_nano: end,
            attributes: Vec::new(),
            events: Vec::new(),
            links: Vec::new(),
            status_code: 0,
            status_message: String::new(),
            resource_attributes: Arc::from(Vec::new()),
            scope_name: "".into(),
            scope_version: "".into(),
        }
    }

    fn ingest_spans(
        gate: DiskGate,
        spans: Vec<Span>,
        received: u64,
    ) -> (Result<u64, Error>, Vec<Span>) {
        let ingest = Ingest::new(TraceFake::default(), gate, Config::default());
        let result = {
            let mut future = std::pin::pin!(ingest.traces(spans, 0, received));
            let Poll::Ready(result) = future
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
            else {
                panic!("ingest did not finish in one poll");
            };
            result
        };
        (result, ingest.store.spans.into_inner().unwrap())
    }

    #[test]
    fn span_start_time_is_kept() {
        let (result, stored) = ingest_spans(DiskGate::open(), vec![span(3, 5)], 9);
        result.unwrap();
        assert_eq!(stored[0].start_time_unix_nano, 3);
        assert_eq!(stored[0].end_time_unix_nano, 5);
    }

    #[test]
    fn span_without_start_falls_back_to_end() {
        let (result, stored) = ingest_spans(DiskGate::open(), vec![span(0, 5)], 9);
        result.unwrap();
        assert_eq!(stored[0].start_time_unix_nano, 5);
        assert_eq!(stored[0].end_time_unix_nano, 5);
    }

    #[test]
    fn span_without_times_falls_back_to_received_and_end_stays_zero() {
        let (result, stored) = ingest_spans(DiskGate::open(), vec![span(0, 0)], 9);
        result.unwrap();
        assert_eq!(stored[0].start_time_unix_nano, 9);
        assert_eq!(stored[0].end_time_unix_nano, 0);
    }

    #[test]
    fn span_start_above_i64_max_is_set_aside() {
        let spans = vec![span(1, 2), span(i64::MAX as u64 + 1, 0)];
        let (result, stored) = ingest_spans(DiskGate::open(), spans, 9);
        assert_eq!(result.unwrap(), 1);
        assert_eq!(stored.len(), 1);
    }

    #[test]
    fn span_end_above_i64_max_is_set_aside() {
        let spans = vec![span(1, 2), span(1, i64::MAX as u64 + 1)];
        let (result, stored) = ingest_spans(DiskGate::open(), spans, 9);
        assert_eq!(result.unwrap(), 1);
        assert_eq!(stored.len(), 1);
    }

    #[test]
    fn empty_spans_skip_the_store() {
        let (result, stored) = ingest_spans(DiskGate::open(), Vec::new(), 9);
        result.unwrap();
        assert!(stored.is_empty());
    }

    #[test]
    fn closed_gate_refuses_spans_without_calling_the_store() {
        let (result, stored) = ingest_spans(DiskGate::default(), vec![span(1, 2)], 9);
        assert!(matches!(result, Err(Error::DiskFull)));
        assert!(stored.is_empty());
    }

    #[test]
    fn closed_gate_acknowledges_an_empty_span_batch() {
        let (result, stored) = ingest_spans(DiskGate::default(), Vec::new(), 9);
        result.unwrap();
        assert!(stored.is_empty());
    }

    struct FailingMetrics(fn() -> Error);

    impl MetricStore for FailingMetrics {
        fn append(&self, _: Vec<Point>) -> impl Future<Output = Result<(), Error>> + Send {
            std::future::ready(Err((self.0)()))
        }

        fn aggregate(
            &self,
            _: MetricQuery,
        ) -> impl Future<Output = Result<MetricResult, QueryError>> + Send {
            std::future::ready(Err(QueryError::StorageUnavailable))
        }

        fn names(
            &self,
            _: u64,
            _: u64,
            _: usize,
        ) -> impl Future<Output = Result<Vec<MetricName>, QueryError>> + Send {
            std::future::ready(Err(QueryError::StorageUnavailable))
        }

        fn tags(
            &self,
            _: String,
            _: u64,
            _: u64,
        ) -> impl Future<Output = Result<MetricTags, QueryError>> + Send {
            std::future::ready(Err(QueryError::StorageUnavailable))
        }
    }

    /// Refused counts, one per reason, in the order of `REFUSED_REASONS`.
    fn refused_counts(counts: &IngestCounts) -> [i64; 3] {
        let points = counts.points(0, 0);
        ["disk_full", "storage_unavailable", "write_failed"].map(|reason| {
            crate::self_metrics::count_of(&points, "tinyobserve.ingest.refused", reason).unwrap()
        })
    }

    #[test]
    fn refused_batches_are_counted_per_reason() {
        let closed = Ingest::new(
            MetricFake::default(),
            DiskGate::default(),
            Config::default(),
        );
        let _ = poll_ready(closed.metrics(vec![point(1, 0)], 0, 9));
        assert_eq!(refused_counts(&closed.counts()), [1, 0, 0]);

        let unavailable = Ingest::new(
            FailingMetrics(|| Error::StorageUnavailable),
            DiskGate::open(),
            Config::default(),
        );
        let _ = poll_ready(unavailable.metrics(vec![point(1, 0)], 0, 9));
        assert_eq!(refused_counts(&unavailable.counts()), [0, 1, 0]);

        let failed = Ingest::new(
            FailingMetrics(|| Error::WriteFailed("boom".into())),
            DiskGate::open(),
            Config::default(),
        );
        let _ = poll_ready(failed.metrics(vec![point(1, 0)], 0, 9));
        let _ = poll_ready(failed.metrics(vec![point(1, 0)], 0, 9));
        assert_eq!(refused_counts(&failed.counts()), [0, 0, 2]);
    }

    #[test]
    fn refusing_early_counts_a_disk_full_batch() {
        let closed = Ingest::new(
            MetricFake::default(),
            DiskGate::default(),
            Config::default(),
        );
        assert!(matches!(closed.refuse_if_full(), Err(Error::DiskFull)));
        assert!(matches!(closed.refuse_if_full(), Err(Error::DiskFull)));
        assert_eq!(refused_counts(&closed.counts()), [2, 0, 0]);

        let open = Ingest::new(MetricFake::default(), DiskGate::open(), Config::default());
        assert!(open.refuse_if_full().is_ok());
        assert_eq!(refused_counts(&open.counts()), [0; 3]);
    }

    #[test]
    fn logs_and_traces_refusals_are_counted() {
        let logs = Ingest::new(Fake::default(), DiskGate::default(), Config::default());
        let _ = poll_ready(logs.logs(vec![log(1, 0)], 9));
        assert_eq!(refused_counts(&logs.counts()), [1, 0, 0]);
    }

    #[test]
    fn accepted_and_empty_batches_count_nothing() {
        let metrics = Ingest::new(MetricFake::default(), DiskGate::open(), Config::default());
        poll_ready(metrics.metrics(vec![point(1, 0)], 0, 9)).unwrap();
        poll_ready(metrics.metrics(Vec::new(), 0, 9)).unwrap();
        assert_eq!(refused_counts(&metrics.counts()), [0; 3]);

        let closed = Ingest::new(
            MetricFake::default(),
            DiskGate::default(),
            Config::default(),
        );
        poll_ready(closed.metrics(Vec::new(), 0, 9)).unwrap();
        assert_eq!(refused_counts(&closed.counts()), [0; 3]);

        let logs = Ingest::new(Fake::default(), DiskGate::open(), Config::default());
        poll_ready(logs.logs(vec![log(1, 0)], 9)).unwrap();
        let traces = Ingest::new(TraceFake::default(), DiskGate::open(), Config::default());
        poll_ready(traces.traces(vec![span(1, 2)], 0, 9)).unwrap();
        assert_eq!(refused_counts(&logs.counts()), [0; 3]);
        assert_eq!(refused_counts(&traces.counts()), [0; 3]);
    }

    fn set_aside_counts(counts: &IngestCounts) -> [i64; 3] {
        let points = counts.points(0, 0);
        ["unsupported_point_kind", "invalid_span_id", "out_of_window"].map(|reason| {
            crate::self_metrics::count_of(&points, "tinyobserve.ingest.set_aside", reason).unwrap()
        })
    }

    #[test]
    fn set_aside_records_are_counted_per_reason_after_commit() {
        let metrics = Ingest::new(MetricFake::default(), DiskGate::open(), Config::default());
        poll_ready(metrics.metrics(vec![point(1, 0)], 3, 9)).unwrap();
        assert_eq!(set_aside_counts(&metrics.counts()), [3, 0, 0]);

        let traces = Ingest::new(TraceFake::default(), DiskGate::open(), Config::default());
        poll_ready(traces.traces(vec![span(1, 2)], 2, 9)).unwrap();
        assert_eq!(set_aside_counts(&traces.counts()), [0, 2, 0]);
    }

    #[test]
    fn direct_ingest_of_an_empty_input_counts_its_set_aside_records_with_the_gate_closed() {
        let metrics = Ingest::new(
            MetricFake::default(),
            DiskGate::default(),
            Config::default(),
        );
        poll_ready(metrics.metrics(Vec::new(), 3, 9)).unwrap();
        assert_eq!(set_aside_counts(&metrics.counts()), [3, 0, 0]);
        assert_eq!(refused_counts(&metrics.counts()), [0; 3]);

        let traces = Ingest::new(TraceFake::default(), DiskGate::default(), Config::default());
        poll_ready(traces.traces(Vec::new(), 2, 9)).unwrap();
        assert_eq!(set_aside_counts(&traces.counts()), [0, 2, 0]);
        assert_eq!(refused_counts(&traces.counts()), [0; 3]);
    }

    #[test]
    fn set_aside_is_not_counted_when_the_batch_is_refused() {
        let closed = Ingest::new(
            MetricFake::default(),
            DiskGate::default(),
            Config::default(),
        );
        let _ = poll_ready(closed.metrics(vec![point(1, 0)], 3, 9));
        assert_eq!(refused_counts(&closed.counts()), [1, 0, 0]);
        assert_eq!(set_aside_counts(&closed.counts()), [0, 0, 0]);

        let failing = Ingest::new(
            FailingMetrics(|| Error::StorageUnavailable),
            DiskGate::open(),
            Config::default(),
        );
        let _ = poll_ready(failing.metrics(vec![point(1, 0)], 3, 9));
        assert_eq!(refused_counts(&failing.counts()), [0, 1, 0]);
        assert_eq!(set_aside_counts(&failing.counts()), [0, 0, 0]);

        let traces = Ingest::new(TraceFake::default(), DiskGate::default(), Config::default());
        let _ = poll_ready(traces.traces(vec![span(1, 2)], 2, 9));
        assert_eq!(refused_counts(&traces.counts()), [1, 0, 0]);
        assert_eq!(set_aside_counts(&traces.counts()), [0, 0, 0]);
    }

    #[test]
    fn out_of_window_records_are_counted() {
        let logs = Ingest::new(Fake::default(), DiskGate::open(), Config::default());
        poll_ready(logs.logs(vec![log(1, 0), log(i64::MAX as u64 + 1, 0)], 9)).unwrap();
        assert_eq!(set_aside_counts(&logs.counts()), [0, 0, 1]);

        let metrics = Ingest::new(MetricFake::default(), DiskGate::open(), Config::default());
        let points = vec![point(1, 0), point(i64::MAX as u64 + 1, 0)];
        poll_ready(metrics.metrics(points, 3, 9)).unwrap();
        assert_eq!(set_aside_counts(&metrics.counts()), [3, 0, 1]);

        let traces = Ingest::new(TraceFake::default(), DiskGate::open(), Config::default());
        poll_ready(traces.traces(vec![span(1, 2), span(i64::MAX as u64 + 1, 0)], 2, 9)).unwrap();
        assert_eq!(set_aside_counts(&traces.counts()), [0, 2, 1]);
    }

    #[test]
    fn out_of_window_is_not_counted_when_the_batch_is_refused() {
        let closed = Ingest::new(Fake::default(), DiskGate::default(), Config::default());
        let records = vec![log(1, 0), log(i64::MAX as u64 + 1, 0)];
        let _ = poll_ready(closed.logs(records, 9));
        assert_eq!(refused_counts(&closed.counts()), [1, 0, 0]);
        assert_eq!(set_aside_counts(&closed.counts()), [0, 0, 0]);
    }
}
