mod metrics;
pub use metrics::*;
mod query;
pub use query::*;
mod disk;
pub use disk::*;
mod retention;
pub use retention::*;
mod tokens;
pub use tokens::*;
mod traces;
pub use traces::*;

use std::num::TryFromIntError;
use std::sync::Arc;

/// `SQLite` integers are signed, so a nanosecond timestamp above `i64::MAX` is an error.
pub fn nanos_to_sql(nanos: u64) -> Result<i64, TryFromIntError> {
    i64::try_from(nanos)
}

/// The inverse of [`nanos_to_sql`]: a negative stored value is an error.
pub fn nanos_from_sql(stored: i64) -> Result<u64, TryFromIntError> {
    u64::try_from(stored)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Signal {
    Logs,
    Metrics,
    Traces,
}

impl Signal {
    pub const ALL: [Self; 3] = [Self::Logs, Self::Metrics, Self::Traces];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Logs => "logs",
            Self::Metrics => "metrics",
            Self::Traces => "traces",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum AnyValue {
    Empty,
    String(String),
    Bool(bool),
    Int(i64),
    Double(f64),
    Array(Vec<Self>),
    KeyValueList(Vec<KeyValue>),
    Bytes(Vec<u8>),
}

/// `None` is an absent value, `Some(AnyValue::Empty)` a present but empty one.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyValue {
    pub key: String,
    pub value: Option<AnyValue>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LogRecord {
    pub time_unix_nano: u64,
    pub observed_time_unix_nano: u64,
    pub severity_number: i32,
    pub severity_text: String,
    pub body: Option<AnyValue>,
    pub attributes: Vec<KeyValue>,
    pub resource_attributes: Arc<[KeyValue]>,
    pub scope_name: Arc<str>,
    pub scope_version: Arc<str>,
    pub trace_id: Vec<u8>,
    pub span_id: Vec<u8>,
    pub flags: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Temporality {
    Unspecified,
    Delta,
    Cumulative,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Number {
    Int(i64),
    Double(f64),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Histogram {
    pub count: u64,
    pub sum: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub bucket_counts: Vec<u64>,
    pub explicit_bounds: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PointValue {
    Gauge(Number),
    Sum {
        value: Number,
        monotonic: bool,
        temporality: Temporality,
    },
    Histogram {
        histogram: Histogram,
        temporality: Temporality,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Point {
    pub name: Arc<str>,
    pub unit: Arc<str>,
    pub resource_attributes: Arc<[KeyValue]>,
    pub attributes: Vec<KeyValue>,
    pub start_time_unix_nano: u64,
    pub time_unix_nano: u64,
    pub flags: u32,
    pub value: PointValue,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpanEvent {
    pub time_unix_nano: u64,
    pub name: String,
    pub attributes: Vec<KeyValue>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpanLink {
    pub trace_id: Vec<u8>,
    pub span_id: Vec<u8>,
    pub trace_state: String,
    pub attributes: Vec<KeyValue>,
    pub flags: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub trace_id: Vec<u8>,
    pub span_id: Vec<u8>,
    pub parent_span_id: Vec<u8>,
    pub trace_state: String,
    pub flags: u32,
    pub name: String,
    pub kind: i32,
    pub start_time_unix_nano: u64,
    pub end_time_unix_nano: u64,
    pub attributes: Vec<KeyValue>,
    pub events: Vec<SpanEvent>,
    pub links: Vec<SpanLink>,
    pub status_code: i32,
    pub status_message: String,
    pub resource_attributes: Arc<[KeyValue]>,
    pub scope_name: Arc<str>,
    pub scope_version: Arc<str>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("timestamp out of range")]
    TimestampOutOfRange,
    #[error("storage is not available")]
    StorageUnavailable,
    #[error("write failed: {0}")]
    WriteFailed(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("disk is above its cap")]
    DiskFull,
}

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
}

pub trait MetricStore: Send + Sync {
    /// Resolves only after the points are committed.
    fn append(&self, points: Vec<Point>) -> impl Future<Output = Result<(), Error>> + Send;

    fn aggregate(
        &self,
        query: MetricQuery,
    ) -> impl Future<Output = Result<MetricResult, QueryError>> + Send;

    /// Distinct (name, kind, unit) entries with a series in the range, ascending, at most `limit`.
    fn names(
        &self,
        start_unix_nano: u64,
        end_unix_nano: u64,
        limit: usize,
    ) -> impl Future<Output = Result<Vec<MetricName>, QueryError>> + Send;
}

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

pub trait PartitionStore: Send + Sync {
    /// Drops every partition of `signal` entirely before `cutoff_unix_nano`; partitions at or
    /// after it are kept whole. `now_unix_nano` lets the adapter ignore future-dated partitions.
    fn drop_partitions_before(
        &self,
        signal: Signal,
        cutoff_unix_nano: u64,
        now_unix_nano: u64,
    ) -> impl Future<Output = Result<(), Error>> + Send;

    /// Drops every signal's files of the oldest day before today. Returns false when no such
    /// day is left. Never drops today.
    fn drop_oldest_day(
        &self,
        now_unix_nano: u64,
    ) -> impl Future<Output = Result<bool, Error>> + Send;
}

pub struct Ingest<S> {
    store: S,
    gate: DiskGate,
}

impl<S> Ingest<S> {
    pub fn new(store: S, gate: DiskGate) -> Self {
        Self { store, gate }
    }
}

impl<S: MetricStore> Ingest<S> {
    pub async fn metrics(
        &self,
        mut points: Vec<Point>,
        received_unix_nano: u64,
    ) -> Result<(), Error> {
        if points.is_empty() {
            return Ok(());
        }
        for point in &mut points {
            if point.time_unix_nano == 0 {
                point.time_unix_nano = received_unix_nano;
            }
            if point.time_unix_nano > i64::MAX as u64
                || point.start_time_unix_nano > i64::MAX as u64
            {
                return Err(Error::TimestampOutOfRange);
            }
        }
        if self.gate.is_full() {
            return Err(Error::DiskFull);
        }
        self.store.append(points).await
    }
}

impl<S: TraceStore> Ingest<S> {
    pub async fn traces(&self, mut spans: Vec<Span>, received_unix_nano: u64) -> Result<(), Error> {
        if spans.is_empty() {
            return Ok(());
        }
        for span in &mut spans {
            if span.start_time_unix_nano == 0 {
                span.start_time_unix_nano = if span.end_time_unix_nano != 0 {
                    span.end_time_unix_nano
                } else {
                    received_unix_nano
                };
            }
            if span.start_time_unix_nano > i64::MAX as u64
                || span.end_time_unix_nano > i64::MAX as u64
            {
                return Err(Error::TimestampOutOfRange);
            }
        }
        if self.gate.is_full() {
            return Err(Error::DiskFull);
        }
        self.store.append(spans).await
    }
}

impl<S: LogStore> Ingest<S> {
    pub async fn logs(
        &self,
        mut records: Vec<LogRecord>,
        received_unix_nano: u64,
    ) -> Result<(), Error> {
        if records.is_empty() {
            return Ok(());
        }
        for record in &mut records {
            let time = [record.time_unix_nano, record.observed_time_unix_nano]
                .into_iter()
                .find(|time| *time != 0)
                .unwrap_or(received_unix_nano);
            if time > i64::MAX as u64 {
                return Err(Error::TimestampOutOfRange);
            }
            record.time_unix_nano = time;
        }
        if self.gate.is_full() {
            return Err(Error::DiskFull);
        }
        self.store.append(records).await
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
                next: None,
            }))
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

    fn ingest(records: Vec<LogRecord>, received: u64) -> (Result<(), Error>, Vec<LogRecord>) {
        ingest_with(DiskGate::open(), records, received)
    }

    fn ingest_with(
        gate: DiskGate,
        records: Vec<LogRecord>,
        received: u64,
    ) -> (Result<(), Error>, Vec<LogRecord>) {
        let ingest = Ingest::new(Fake::default(), gate);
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
    fn timestamp_above_i64_max_is_rejected() {
        let (result, stored) = ingest(vec![log(1, 0), log(i64::MAX as u64 + 1, 0)], 9);
        assert!(matches!(result, Err(Error::TimestampOutOfRange)));
        assert!(stored.is_empty());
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

    #[test]
    fn closed_gate_does_not_mask_a_bad_timestamp() {
        let records = vec![log(i64::MAX as u64 + 1, 0)];
        let (result, _) = ingest_with(DiskGate::default(), records, 9);
        assert!(matches!(result, Err(Error::TimestampOutOfRange)));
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
    }

    #[derive(Default)]
    struct MetricSearchFake {
        queries: Arc<Mutex<Vec<MetricQuery>>>,
        names: Arc<Mutex<Vec<(u64, u64, usize)>>>,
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
                })
                .collect()))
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
    ) -> (Result<(), Error>, Vec<Point>) {
        let ingest = Ingest::new(MetricFake::default(), gate);
        let result = {
            let mut future = std::pin::pin!(ingest.metrics(points, received));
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
    fn point_time_above_i64_max_is_rejected() {
        let points = vec![point(1, 0), point(i64::MAX as u64 + 1, 0)];
        let (result, stored) = ingest_points(DiskGate::open(), points, 9);
        assert!(matches!(result, Err(Error::TimestampOutOfRange)));
        assert!(stored.is_empty());
    }

    #[test]
    fn point_start_time_above_i64_max_is_rejected() {
        let points = vec![point(1, 0), point(1, i64::MAX as u64 + 1)];
        let (result, stored) = ingest_points(DiskGate::open(), points, 9);
        assert!(matches!(result, Err(Error::TimestampOutOfRange)));
        assert!(stored.is_empty());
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

    #[test]
    fn closed_gate_does_not_mask_a_bad_point_timestamp() {
        let points = vec![point(i64::MAX as u64 + 1, 0)];
        let (result, _) = ingest_points(DiskGate::default(), points, 9);
        assert!(matches!(result, Err(Error::TimestampOutOfRange)));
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
    ) -> (Result<(), Error>, Vec<Span>) {
        let ingest = Ingest::new(TraceFake::default(), gate);
        let result = {
            let mut future = std::pin::pin!(ingest.traces(spans, received));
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
    fn span_start_above_i64_max_is_rejected() {
        let spans = vec![span(1, 2), span(i64::MAX as u64 + 1, 0)];
        let (result, stored) = ingest_spans(DiskGate::open(), spans, 9);
        assert!(matches!(result, Err(Error::TimestampOutOfRange)));
        assert!(stored.is_empty());
    }

    #[test]
    fn span_end_above_i64_max_is_rejected() {
        let spans = vec![span(1, 2), span(1, i64::MAX as u64 + 1)];
        let (result, stored) = ingest_spans(DiskGate::open(), spans, 9);
        assert!(matches!(result, Err(Error::TimestampOutOfRange)));
        assert!(stored.is_empty());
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

    #[test]
    fn closed_gate_does_not_mask_a_bad_span_timestamp() {
        let spans = vec![span(1, i64::MAX as u64 + 1)];
        let (result, _) = ingest_spans(DiskGate::default(), spans, 9);
        assert!(matches!(result, Err(Error::TimestampOutOfRange)));
    }
}
