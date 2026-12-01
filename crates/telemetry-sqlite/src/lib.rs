use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use prost::Message;
use rusqlite::{Connection, OpenFlags, params};
use serde::Deserialize;
use tokio::sync::{mpsc, oneshot};

use tinyobserve_telemetry::{
    self as telemetry, Aggregator, AnyValue, Cursor, KeyValue, LogRecord, MetricKind, MetricLimits,
    MetricQuery, MetricResult, Number, Page, Point, PointValue, Query, QueryError, Signal, Span,
    SpanEvent, SpanLink, Temporality, Trace, TracePage, TraceQuery, TraceRoot, TraceSummary,
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub data_dir: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Decode(#[from] prost::DecodeError),
    #[error(transparent)]
    OutOfRange(#[from] std::num::TryFromIntError),
    #[error(transparent)]
    Query(#[from] QueryError),
}

const NANOS_PER_DAY: u64 = 86_400_000_000_000;
const MAX_CACHED_FILES: usize = 4;
// Must stay at least the ingest in-flight limit, or accepted requests could be refused here.
const QUEUE_DEPTH: usize = 4;
// One executing job plus QUEUE_DEPTH queued jobs can all fail from one
// transient fault, so the limit sits above that.
const MAX_WRITE_FAILURES: usize = 6;
// Bounds how long an abandoned search can hold the reader thread, so it must stay
// at or below the API search timeout minimum of 1s.
const SEARCH_BUSY_TIMEOUT: Duration = Duration::from_secs(1);
// Interrupts a trace read statement so a large sort or aggregate cannot hold the reader
// thread. Keep it aligned with the default API search timeout.
const STATEMENT_DEADLINE: Duration = Duration::from_secs(10);
/// Spans one trace lookup returns.
const MAX_TRACE_SPANS: usize = 10_000;
// API in-flight limit plus one alerting read, or accepted searches could be refused here.
const READ_QUEUE_DEPTH: usize = 5;
/// Points one metric query may read, baselines included.
pub const MAX_METRIC_ROWS: usize = 2_000_000;
/// Day files before the first day of a query that are searched for a baseline point.
const BASELINE_DAYS: u64 = 1;

/// Limits per `search` call, counted in stored bytes. JSON output can be larger than
/// stored bytes (hex doubles `Bytes`, escaping up to 6x), so responses stay within that factor.
#[derive(Debug, Clone, Copy)]
pub struct Budget {
    pub rows: usize,
    pub examined_bytes: usize,
    pub kept_bytes: usize,
}

pub const DEFAULT_BUDGET: Budget = Budget {
    rows: 50_000,
    examined_bytes: 32 << 20,
    kept_bytes: 2 << 20,
};

// Stored blobs use the OTLP wire layout, so the tags here must never change.
mod wire {
    use prost::Message;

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
            String(String),
            #[prost(bool, tag = "2")]
            Bool(bool),
            #[prost(int64, tag = "3")]
            Int(i64),
            #[prost(double, tag = "4")]
            Double(f64),
            #[prost(message, tag = "5")]
            Array(super::ArrayValue),
            #[prost(message, tag = "6")]
            Kvlist(super::KeyValueList),
            #[prost(bytes = "vec", tag = "7")]
            Bytes(Vec<u8>),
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

    // Tags follow OTLP HistogramDataPoint.
    #[derive(Clone, PartialEq, Message)]
    pub struct Histogram {
        #[prost(fixed64, tag = "4")]
        pub count: u64,
        #[prost(double, optional, tag = "5")]
        pub sum: Option<f64>,
        #[prost(fixed64, repeated, tag = "6")]
        pub bucket_counts: Vec<u64>,
        #[prost(double, repeated, tag = "7")]
        pub explicit_bounds: Vec<f64>,
        #[prost(double, optional, tag = "11")]
        pub min: Option<f64>,
        #[prost(double, optional, tag = "12")]
        pub max: Option<f64>,
    }

    // Events and Links use the tags they have in OTLP Span, so each blob is a partial Span.
    #[derive(Clone, PartialEq, Message)]
    pub struct Event {
        #[prost(fixed64, tag = "1")]
        pub time_unix_nano: u64,
        #[prost(string, tag = "2")]
        pub name: String,
        #[prost(message, repeated, tag = "3")]
        pub attributes: Vec<KeyValue>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Link {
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

    #[derive(Clone, PartialEq, Message)]
    pub struct Events {
        #[prost(message, repeated, tag = "11")]
        pub events: Vec<Event>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Links {
        #[prost(message, repeated, tag = "13")]
        pub links: Vec<Link>,
    }
}

// Rows are only appended and files never vacuumed, so rowids stay stable
// and search cursors rely on it.
const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS logs(
    time INTEGER NOT NULL,
    observed INTEGER NOT NULL,
    severity_number INTEGER NOT NULL,
    severity_text TEXT NOT NULL,
    scope_name TEXT NOT NULL,
    scope_version TEXT NOT NULL,
    body BLOB,
    attributes BLOB NOT NULL,
    resource_attributes BLOB NOT NULL,
    trace_id BLOB NOT NULL,
    span_id BLOB NOT NULL,
    flags INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS logs_time ON logs(time);";

// A Series is one metric of one resource with one set of point attributes. Its id is a hash, so
// the rare 64-bit collision is accepted.
const METRICS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS series(
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    unit TEXT NOT NULL,
    kind INTEGER NOT NULL,
    monotonic INTEGER NOT NULL,
    temporality INTEGER NOT NULL,
    resource_attributes BLOB NOT NULL,
    attributes BLOB NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS points(
    series INTEGER NOT NULL,
    time INTEGER NOT NULL,
    start_time INTEGER NOT NULL,
    flags INTEGER NOT NULL,
    value ANY
) STRICT;
CREATE INDEX IF NOT EXISTS points_series_time ON points(series, time);";

// Attributes are high cardinality, so they are stored but not indexed.
const TRACES_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS spans(
    trace_id BLOB NOT NULL,
    span_id BLOB NOT NULL,
    parent_span_id BLOB NOT NULL,
    trace_state TEXT NOT NULL,
    flags INTEGER NOT NULL,
    name TEXT NOT NULL,
    kind INTEGER NOT NULL,
    start_time INTEGER NOT NULL,
    end_time INTEGER NOT NULL,
    status_code INTEGER NOT NULL,
    status_message TEXT NOT NULL,
    scope_name TEXT NOT NULL,
    scope_version TEXT NOT NULL,
    attributes BLOB NOT NULL,
    resource_attributes BLOB NOT NULL,
    events BLOB NOT NULL,
    links BLOB NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS spans_trace_id ON spans(trace_id);";

const SPAN_COLUMNS: &str = "trace_id, span_id, parent_span_id, trace_state, flags, name, kind,
    start_time, end_time, status_code, status_message, scope_name, scope_version,
    attributes, resource_attributes, events, links";

// Stored bytes of one span row, as a SQL expression.
const SPAN_SIZE: &str = "length(trace_id) + length(span_id) + length(parent_span_id)
    + length(CAST(trace_state AS BLOB)) + length(CAST(name AS BLOB))
    + length(CAST(status_message AS BLOB)) + length(CAST(scope_name AS BLOB))
    + length(CAST(scope_version AS BLOB)) + length(attributes) + length(resource_attributes)
    + length(events) + length(links)";

const IS_ROOT: &str =
    "(length(parent_span_id) = 0 OR parent_span_id = zeroblob(length(parent_span_id)))";

const KIND_GAUGE: i64 = 1;
const KIND_SUM: i64 = 2;
const KIND_HISTOGRAM: i64 = 3;

#[cfg(any(test, all(feature = "fault-injection", debug_assertions)))]
pub const PANIC_WRITER: &str = "tinyobserve-fault-panic-writer";
#[cfg(any(test, all(feature = "fault-injection", debug_assertions)))]
pub const FAIL_WRITE: &str = "tinyobserve-fault-fail-write";
#[cfg(all(feature = "fault-injection", debug_assertions))]
pub const FAKE_DISK_USAGE: &str = "tinyobserve-fault-disk-usage";

type Reply = oneshot::Sender<Result<(), Error>>;

fn reply_write(result: Result<(), Error>, failures: &mut usize, reply: Reply) -> bool {
    let keep_going = match &result {
        Ok(()) => {
            *failures = 0;
            true
        }
        Err(err) => {
            *failures += 1;
            if *failures < MAX_WRITE_FAILURES {
                eprintln!("write failed: {err}");
                true
            } else {
                eprintln!(
                    "storage writer stopped: {failures} consecutive write failures, last: {err}"
                );
                false
            }
        }
    };
    let _ = reply.send(result);
    keep_going
}

enum Job {
    Append(Vec<LogRecord>, Reply),
    AppendMetrics(Vec<Point>, Reply),
    AppendTraces(Vec<Span>, Reply),
    Drop(Signal, u64, u64, Reply),
    DropOldest(u64, oneshot::Sender<Result<bool, Error>>),
}

enum Read {
    Logs(
        Query,
        usize,
        Option<Cursor>,
        oneshot::Sender<Result<Page, Error>>,
    ),
    Metrics(
        MetricQuery,
        oneshot::Sender<Result<MetricResult, QueryError>>,
    ),
    MetricNames(
        Range<u64>,
        usize,
        oneshot::Sender<Result<Vec<telemetry::MetricName>, QueryError>>,
    ),
    Traces(
        TraceQuery,
        usize,
        Option<Cursor>,
        oneshot::Sender<Result<TracePage, QueryError>>,
    ),
    Trace(Vec<u8>, oneshot::Sender<Result<Option<Trace>, QueryError>>),
}

fn query_error(err: Error) -> QueryError {
    match err {
        Error::Query(err) => err,
        Error::Sqlite(rusqlite::Error::SqliteFailure(failure, _))
            if failure.code == rusqlite::ErrorCode::OperationInterrupted =>
        {
            QueryError::TimedOut
        }
        err => QueryError::ReadFailed(err.into()),
    }
}

#[derive(Clone)]
pub struct SqliteLogStore {
    jobs: mpsc::Sender<Job>,
    reads: mpsc::Sender<Read>,
    data_dir: Arc<Path>,
}

impl SqliteLogStore {
    pub fn start(data_dir: &Path) -> Result<Self, Error> {
        Self::start_with(data_dir, STATEMENT_DEADLINE)
    }

    fn start_with(data_dir: &Path, statement_deadline: Duration) -> Result<Self, Error> {
        let mut store = SqliteStore::open(data_dir)?;
        store.statement_deadline = statement_deadline;
        let reader = store.reader();
        let (reads, mut read_queue) = mpsc::channel::<Read>(READ_QUEUE_DEPTH);
        thread::Builder::new()
            .name("storage-reader".into())
            .spawn(move || {
                while let Some(read) = read_queue.blocking_recv() {
                    match read {
                        Read::Logs(query, limit, after, reply) => {
                            let result =
                                reader.search(&query, limit, after, DEFAULT_BUDGET, || {
                                    reply.is_closed()
                                });
                            let _ = reply.send(result);
                        }
                        Read::Metrics(query, reply) => {
                            let result = reader
                                .aggregate_metrics(
                                    &query,
                                    telemetry::DEFAULT_METRIC_LIMITS,
                                    MAX_METRIC_ROWS,
                                    || reply.is_closed(),
                                )
                                .map_err(query_error);
                            let _ = reply.send(result);
                        }
                        Read::MetricNames(range, limit, reply) => {
                            let result = reader
                                .metric_names(range, limit, || reply.is_closed())
                                .map_err(query_error);
                            let _ = reply.send(result);
                        }
                        Read::Traces(query, limit, after, reply) => {
                            let result = reader
                                .search_traces(&query, limit, after, DEFAULT_BUDGET, || {
                                    reply.is_closed()
                                })
                                .map_err(query_error);
                            let _ = reply.send(result);
                        }
                        Read::Trace(trace_id, reply) => {
                            let result = reader
                                .trace(&trace_id, || reply.is_closed())
                                .map_err(query_error);
                            let _ = reply.send(result);
                        }
                    }
                }
            })?;
        let (jobs, mut queue) = mpsc::channel::<Job>(QUEUE_DEPTH);
        thread::Builder::new().name("storage-writer".into()).spawn(move || {
            let mut failures = 0;
            while let Some(job) = queue.blocking_recv() {
                match job {
                    Job::Append(records, reply) => {
                        if !reply_write(store.append(&records), &mut failures, reply) {
                            break;
                        }
                    }
                    Job::AppendMetrics(points, reply) => {
                        if !reply_write(store.append_metrics(&points), &mut failures, reply) {
                            break;
                        }
                    }
                    Job::AppendTraces(spans, reply) => {
                        if !reply_write(store.append_traces(&spans), &mut failures, reply) {
                            break;
                        }
                    }
                    Job::Drop(signal, cutoff, now, reply) => {
                        let result = match store.drop_before(signal, cutoff, now) {
                            Ok(Dropped::Refused) => {
                                eprintln!(
                                    "retention refused for {}: every day file is expired, check the clock",
                                    signal.as_str()
                                );
                                Ok(())
                            }
                            Ok(Dropped::Days(_)) => Ok(()),
                            Err(err) => {
                                eprintln!("retention failed for {}: {err}", signal.as_str());
                                Err(err)
                            }
                        };
                        let _ = reply.send(result);
                    }
                    Job::DropOldest(now, reply) => {
                        let result = match store.drop_oldest(now) {
                            Ok(Some(day)) => {
                                eprintln!("disk cap deleted {}", day_name(day));
                                Ok(true)
                            }
                            Ok(None) => Ok(false),
                            Err(err) => {
                                eprintln!("disk cap failed: {err}");
                                Err(err)
                            }
                        };
                        let _ = reply.send(result);
                    }
                }
            }
        })?;
        Ok(Self {
            jobs,
            reads,
            data_dir: Arc::from(data_dir),
        })
    }

    /// Resolves once the writer thread is gone.
    pub async fn writer_stopped(&self) {
        self.jobs.closed().await
    }

    /// Queues one read for the reader thread and waits for its reply.
    async fn ask<T>(&self, read: impl FnOnce(oneshot::Sender<T>) -> Read) -> Result<T, QueryError> {
        let (reply, answer) = oneshot::channel();
        self.reads
            .try_send(read(reply))
            .map_err(|_| QueryError::StorageUnavailable)?;
        answer
            .await
            .map_err(|_| QueryError::ReadFailed("reader stopped".into()))
    }

    /// Resolves once the reader thread is gone.
    pub async fn reader_stopped(&self) {
        self.reads.closed().await
    }
}

impl telemetry::LogStore for SqliteLogStore {
    async fn append(&self, records: Vec<LogRecord>) -> Result<(), telemetry::Error> {
        let (reply, committed) = oneshot::channel();
        self.jobs
            .try_send(Job::Append(records, reply))
            .map_err(|_| telemetry::Error::StorageUnavailable)?;
        match committed.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => Err(telemetry::Error::WriteFailed(err.into())),
            Err(_) => Err(telemetry::Error::WriteFailed("writer stopped".into())),
        }
    }

    async fn scan(
        &self,
        query: Query,
        limit: usize,
        after: Option<Cursor>,
    ) -> Result<Page, QueryError> {
        self.ask(|reply| Read::Logs(query, limit, after, reply))
            .await?
            .map_err(|err| QueryError::ReadFailed(err.into()))
    }
}

impl telemetry::MetricStore for SqliteLogStore {
    async fn append(&self, points: Vec<Point>) -> Result<(), telemetry::Error> {
        let (reply, committed) = oneshot::channel();
        self.jobs
            .try_send(Job::AppendMetrics(points, reply))
            .map_err(|_| telemetry::Error::StorageUnavailable)?;
        match committed.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => Err(telemetry::Error::WriteFailed(err.into())),
            Err(_) => Err(telemetry::Error::WriteFailed("writer stopped".into())),
        }
    }

    async fn aggregate(&self, query: MetricQuery) -> Result<MetricResult, QueryError> {
        self.ask(|reply| Read::Metrics(query, reply)).await?
    }

    async fn names(
        &self,
        start_unix_nano: u64,
        end_unix_nano: u64,
        limit: usize,
    ) -> Result<Vec<telemetry::MetricName>, QueryError> {
        self.ask(|reply| Read::MetricNames(start_unix_nano..end_unix_nano, limit, reply))
            .await?
    }
}

impl telemetry::TraceStore for SqliteLogStore {
    async fn append(&self, spans: Vec<Span>) -> Result<(), telemetry::Error> {
        let (reply, committed) = oneshot::channel();
        self.jobs
            .try_send(Job::AppendTraces(spans, reply))
            .map_err(|_| telemetry::Error::StorageUnavailable)?;
        match committed.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => Err(telemetry::Error::WriteFailed(err.into())),
            Err(_) => Err(telemetry::Error::WriteFailed("writer stopped".into())),
        }
    }

    async fn search_traces(
        &self,
        query: TraceQuery,
        limit: usize,
        after: Option<Cursor>,
    ) -> Result<TracePage, QueryError> {
        self.ask(|reply| Read::Traces(query, limit, after, reply))
            .await?
    }

    async fn trace(&self, trace_id: Vec<u8>) -> Result<Option<Trace>, QueryError> {
        self.ask(|reply| Read::Trace(trace_id, reply)).await?
    }
}

/// Outcome of `SqliteStore::drop_before`. `Refused` means every partition had expired,
/// so nothing was deleted.
#[derive(Debug, PartialEq, Eq)]
pub enum Dropped {
    Days(usize),
    Refused,
}

const MAIN_EXT: &str = "sqlite";
const SIDECAR_EXTS: [&str; 3] = ["sqlite-wal", "sqlite-shm", "sqlite-journal"];

impl telemetry::PartitionStore for SqliteLogStore {
    async fn drop_partitions_before(
        &self,
        signal: Signal,
        cutoff_unix_nano: u64,
        now_unix_nano: u64,
    ) -> Result<(), telemetry::Error> {
        let (reply, done) = oneshot::channel();
        self.jobs
            .send(Job::Drop(signal, cutoff_unix_nano, now_unix_nano, reply))
            .await
            .map_err(|_| telemetry::Error::StorageUnavailable)?;
        match done.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => Err(telemetry::Error::WriteFailed(err.into())),
            Err(_) => Err(telemetry::Error::WriteFailed("writer stopped".into())),
        }
    }

    async fn drop_oldest_day(&self, now_unix_nano: u64) -> Result<bool, telemetry::Error> {
        let (reply, done) = oneshot::channel();
        self.jobs
            .send(Job::DropOldest(now_unix_nano, reply))
            .await
            .map_err(|_| telemetry::Error::StorageUnavailable)?;
        match done.await {
            Ok(Ok(dropped)) => Ok(dropped),
            Ok(Err(err)) => Err(telemetry::Error::WriteFailed(err.into())),
            Err(_) => Err(telemetry::Error::WriteFailed("writer stopped".into())),
        }
    }
}

/// Owned days up to `today`, mapped to the extensions of their owned files.
fn owned_days(dir: &Path, today: u64) -> Result<BTreeMap<u64, Vec<&'static str>>, Error> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(err) => return Err(err.into()),
    };
    let mut days: BTreeMap<u64, Vec<&'static str>> = BTreeMap::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some((stem, ext)) = name.split_once('.') else {
            continue;
        };
        let Some(ext) = std::iter::once(MAIN_EXT)
            .chain(SIDECAR_EXTS)
            .find(|known| *known == ext)
        else {
            continue;
        };
        let Some(index) = day_index(stem) else {
            continue;
        };
        if index <= today {
            days.entry(index).or_default().push(ext);
        }
    }
    Ok(days)
}

/// Removes the main file first, then the sidecars.
fn remove_day(dir: &Path, index: u64, owned: &[&str]) -> Result<(), Error> {
    let stem = day_name(index);
    let in_delete_order = std::iter::once(MAIN_EXT).chain(SIDECAR_EXTS);
    for ext in in_delete_order.filter(|ext| owned.contains(ext)) {
        match fs::remove_file(dir.join(format!("{stem}.{ext}"))) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            other => other?,
        }
    }
    Ok(())
}

impl telemetry::DiskSpace for SqliteLogStore {
    async fn usage(&self) -> Result<telemetry::DiskUsage, telemetry::Error> {
        #[cfg(all(feature = "fault-injection", debug_assertions))]
        if let Ok(fake) = fs::read_to_string(self.data_dir.join(FAKE_DISK_USAGE)) {
            return parse_fake_usage(&fake);
        }
        statvfs_usage(&self.data_dir)
    }
}

#[cfg(all(feature = "fault-injection", debug_assertions))]
fn parse_fake_usage(text: &str) -> Result<telemetry::DiskUsage, telemetry::Error> {
    let mut numbers = text.split_whitespace().map(str::parse::<u64>);
    match (numbers.next(), numbers.next(), numbers.next()) {
        (Some(Ok(used_bytes)), Some(Ok(available_bytes)), None) => Ok(telemetry::DiskUsage {
            used_bytes,
            available_bytes,
        }),
        _ => Err(telemetry::Error::StorageUnavailable),
    }
}

#[allow(clippy::useless_conversion)] // statvfs field widths differ between platforms
fn statvfs_usage(path: &Path) -> Result<telemetry::DiskUsage, telemetry::Error> {
    use std::os::unix::ffi::OsStrExt;

    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| telemetry::Error::StorageUnavailable)?;
    let mut raw = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: c_path is a valid NUL-terminated string and raw is a writable statvfs.
    let status = unsafe { libc::statvfs(c_path.as_ptr(), raw.as_mut_ptr()) };
    if status != 0 {
        eprintln!(
            "disk usage failed for {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        );
        return Err(telemetry::Error::StorageUnavailable);
    }
    // SAFETY: statvfs returned 0, so it filled the struct.
    let raw = unsafe { raw.assume_init() };
    usage_from_counters(
        u64::from(raw.f_blocks),
        u64::from(raw.f_bfree),
        u64::from(raw.f_bavail),
        u64::from(raw.f_frsize),
    )
}

/// df semantics: used is blocks minus free, available is what an unprivileged writer can use.
/// Counters that cannot describe a real filesystem are an error, never a benign result.
fn usage_from_counters(
    blocks: u64,
    bfree: u64,
    bavail: u64,
    frsize: u64,
) -> Result<telemetry::DiskUsage, telemetry::Error> {
    if frsize == 0 || blocks == 0 || bfree > blocks {
        return Err(telemetry::Error::StorageUnavailable);
    }
    let used_bytes = (blocks - bfree)
        .checked_mul(frsize)
        .ok_or(telemetry::Error::StorageUnavailable)?;
    let available_bytes = bavail
        .checked_mul(frsize)
        .ok_or(telemetry::Error::StorageUnavailable)?;
    Ok(telemetry::DiskUsage {
        used_bytes,
        available_bytes,
    })
}

fn lock(files: &Mutex<()>) -> std::sync::MutexGuard<'_, ()> {
    files.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct SqliteStore {
    root: PathBuf,
    // Held while files are opened, read or deleted, so a reader never sees a half-dropped day.
    files: Arc<Mutex<()>>,
    statement_deadline: Duration,
    // ponytail: bounded by clearing the whole cache past MAX_CACHED_FILES, use an LRU if reopen cost shows up
    connections: HashMap<(Signal, String), Connection>,
}

impl SqliteStore {
    pub fn open(data_dir: &Path) -> Result<Self, Error> {
        let root = data_dir.to_owned();
        fs::create_dir_all(root.join(Signal::Logs.as_str()))?;
        fs::create_dir_all(root.join(Signal::Metrics.as_str()))?;
        fs::create_dir_all(root.join(Signal::Traces.as_str()))?;
        Ok(Self {
            root,
            files: Arc::default(),
            statement_deadline: STATEMENT_DEADLINE,
            connections: HashMap::new(),
        })
    }

    fn reader(&self) -> Self {
        Self {
            root: self.root.clone(),
            files: Arc::clone(&self.files),
            statement_deadline: self.statement_deadline,
            connections: HashMap::new(),
        }
    }

    fn path(&self, signal: Signal, day: &str) -> PathBuf {
        self.root
            .join(signal.as_str())
            .join(format!("{day}.{MAIN_EXT}"))
    }

    /// Deletes whole days of `signal` older than the cutoff. Compares day indices only, and
    /// refuses when that would leave no day file, which points at a wrong clock.
    pub fn drop_before(
        &mut self,
        signal: Signal,
        cutoff_unix_nano: u64,
        now_unix_nano: u64,
    ) -> Result<Dropped, Error> {
        let files = Arc::clone(&self.files);
        let _guard = lock(&files);
        let dir = self.root.join(signal.as_str());
        let today = now_unix_nano / NANOS_PER_DAY;
        let cut = cutoff_unix_nano / NANOS_PER_DAY;
        let days = owned_days(&dir, today)?;

        let expired: Vec<u64> = days.keys().copied().filter(|index| *index < cut).collect();
        if expired.is_empty() {
            return Ok(Dropped::Days(0));
        }
        let mut eligible = days.iter().filter(|(_, owned)| owned.contains(&MAIN_EXT));
        if eligible.clone().next().is_some() && eligible.all(|(index, _)| *index < cut) {
            return Ok(Dropped::Refused);
        }

        self.connections.clear();
        for index in &expired {
            remove_day(&dir, *index, &days[index])?;
        }
        Ok(Dropped::Days(expired.len()))
    }

    /// Deletes the oldest day found across all signals, from every signal that has it.
    /// Never deletes today or later days. Returns the deleted day index, or `None`.
    pub fn drop_oldest(&mut self, now_unix_nano: u64) -> Result<Option<u64>, Error> {
        let files = Arc::clone(&self.files);
        let _guard = lock(&files);
        let today = now_unix_nano / NANOS_PER_DAY;
        let mut inventories = Vec::new();
        for signal in Signal::ALL {
            let dir = self.root.join(signal.as_str());
            let days = owned_days(&dir, today)?;
            inventories.push((dir, days));
        }
        let Some(oldest) = inventories
            .iter()
            .filter_map(|(_, days)| days.keys().next().copied())
            .filter(|index| *index < today)
            .min()
        else {
            return Ok(None);
        };

        self.connections.clear();
        for (dir, days) in &inventories {
            if let Some(owned) = days.get(&oldest) {
                remove_day(dir, oldest, owned)?;
            }
        }
        Ok(Some(oldest))
    }

    // Sidecars left by a deleted day would be replayed into a fresh file of the same name.
    fn clear_stale_sidecars(&self, main: &Path) -> Result<(), Error> {
        match fs::symlink_metadata(main) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Ok(()),
        }
        for ext in SIDECAR_EXTS {
            let sidecar = main.with_extension(ext);
            match fs::symlink_metadata(&sidecar) {
                Ok(meta) if meta.is_file() => match fs::remove_file(&sidecar) {
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    other => other?,
                },
                Ok(_) => {
                    return Err(std::io::Error::other(format!(
                        "{} is not a regular file",
                        sidecar.display()
                    ))
                    .into());
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
        Ok(())
    }

    fn ensure_open(&mut self, signal: Signal, day: &str) -> Result<(), Error> {
        let key = (signal, day.to_owned());
        if self.connections.contains_key(&key) {
            return Ok(());
        }
        let schema = match signal {
            Signal::Logs => SCHEMA,
            Signal::Metrics => METRICS_SCHEMA,
            Signal::Traces => TRACES_SCHEMA,
        };
        let files = Arc::clone(&self.files);
        let _guard = lock(&files);
        let path = self.path(signal, day);
        self.clear_stale_sidecars(&path)?;
        let conn = Connection::open(path)?;
        conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get::<_, String>(0))?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.execute_batch(schema)?;
        self.connections.insert(key, conn);
        Ok(())
    }

    fn append(&mut self, records: &[LogRecord]) -> Result<(), Error> {
        // Test-only triggers, absent from release builds.
        #[cfg(any(test, all(feature = "fault-injection", debug_assertions)))]
        for record in records {
            if record.severity_text == PANIC_WRITER {
                panic!("fault injection: writer panic");
            }
            if record.severity_text == FAIL_WRITE {
                return Err(std::io::Error::other("injected write failure").into());
            }
        }
        if self.connections.len() > MAX_CACHED_FILES {
            self.connections.clear();
        }

        let mut by_day: BTreeMap<String, Vec<&LogRecord>> = BTreeMap::new();
        for record in records {
            by_day
                .entry(day(record.time_unix_nano))
                .or_default()
                .push(record);
        }
        for day in by_day.keys() {
            self.ensure_open(Signal::Logs, day)?;
        }

        let mut last_resource: Option<(Arc<[KeyValue]>, Vec<u8>)> = None;
        // ponytail: commits across day files aren't atomic; a failure after the first commit makes a retry duplicate earlier days
        for (day, records) in &by_day {
            let Some(conn) = self.connections.get_mut(&(Signal::Logs, day.clone())) else {
                continue;
            };
            let tx = conn.transaction()?;
            {
                let mut insert = tx.prepare(
                    "INSERT INTO logs(time, observed, severity_number, severity_text, scope_name,
                        scope_version, body, attributes, resource_attributes, trace_id, span_id, flags)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                )?;
                for record in records {
                    let resource = match last_resource.take() {
                        Some(cached) if Arc::ptr_eq(&cached.0, &record.resource_attributes) => {
                            cached
                        }
                        _ => (
                            Arc::clone(&record.resource_attributes),
                            encode_attributes(&record.resource_attributes),
                        ),
                    };
                    insert.execute(params![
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
                        resource.1,
                        record.trace_id,
                        record.span_id,
                        i64::from(record.flags),
                    ])?;
                    last_resource = Some(resource);
                }
            }
            tx.commit()?;
        }
        Ok(())
    }

    fn append_metrics(&mut self, points: &[Point]) -> Result<(), Error> {
        if self.connections.len() > MAX_CACHED_FILES {
            self.connections.clear();
        }

        let mut by_day: BTreeMap<String, Vec<&Point>> = BTreeMap::new();
        for point in points {
            by_day
                .entry(day(point.time_unix_nano))
                .or_default()
                .push(point);
        }
        for day in by_day.keys() {
            self.ensure_open(Signal::Metrics, day)?;
        }

        let mut last_resource: Option<(Arc<[KeyValue]>, Vec<u8>)> = None;
        // ponytail: commits across day files aren't atomic; a failure after the first commit makes a retry duplicate earlier days
        for (day, points) in &by_day {
            let Some(conn) = self.connections.get_mut(&(Signal::Metrics, day.clone())) else {
                continue;
            };
            let tx = conn.transaction()?;
            {
                let mut insert_series = tx.prepare(
                    "INSERT OR IGNORE INTO series(id, name, unit, kind, monotonic, temporality,
                        resource_attributes, attributes)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                )?;
                let mut insert_point = tx.prepare(
                    "INSERT INTO points(series, time, start_time, flags, value)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )?;
                for point in points {
                    let resource = match last_resource.take() {
                        Some(cached) if Arc::ptr_eq(&cached.0, &point.resource_attributes) => {
                            cached
                        }
                        _ => (
                            Arc::clone(&point.resource_attributes),
                            encode_sorted(&point.resource_attributes),
                        ),
                    };
                    let attributes = encode_sorted(&point.attributes);
                    let (kind, monotonic, temporality) = series_parts(&point.value);
                    let id = series_id(point, &resource.1, &attributes);
                    insert_series.execute(params![
                        id,
                        &*point.name,
                        &*point.unit,
                        kind,
                        monotonic,
                        temporality,
                        resource.1,
                        attributes,
                    ])?;
                    insert_point.execute(params![
                        id,
                        i64::try_from(point.time_unix_nano)?,
                        i64::try_from(point.start_time_unix_nano)?,
                        i64::from(point.flags),
                        value_to_sql(&point.value),
                    ])?;
                    last_resource = Some(resource);
                }
            }
            tx.commit()?;
        }
        Ok(())
    }

    fn append_traces(&mut self, spans: &[Span]) -> Result<(), Error> {
        if self.connections.len() > MAX_CACHED_FILES {
            self.connections.clear();
        }

        let mut by_day: BTreeMap<String, Vec<&Span>> = BTreeMap::new();
        for span in spans {
            by_day
                .entry(day(span.start_time_unix_nano))
                .or_default()
                .push(span);
        }
        for day in by_day.keys() {
            self.ensure_open(Signal::Traces, day)?;
        }

        let mut last_resource: Option<(Arc<[KeyValue]>, Vec<u8>)> = None;
        // ponytail: commits across day files aren't atomic; a failure after the first commit makes a retry duplicate earlier days
        for (day, spans) in &by_day {
            let Some(conn) = self.connections.get_mut(&(Signal::Traces, day.clone())) else {
                continue;
            };
            let tx = conn.transaction()?;
            {
                let mut insert = tx.prepare(
                    "INSERT INTO spans(trace_id, span_id, parent_span_id, trace_state, flags, name,
                        kind, start_time, end_time, status_code, status_message, scope_name,
                        scope_version, attributes, resource_attributes, events, links)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
                )?;
                for span in spans {
                    let resource = match last_resource.take() {
                        Some(cached) if Arc::ptr_eq(&cached.0, &span.resource_attributes) => cached,
                        _ => (
                            Arc::clone(&span.resource_attributes),
                            encode_attributes(&span.resource_attributes),
                        ),
                    };
                    insert.execute(params![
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
                        resource.1,
                        encode_events(&span.events),
                        encode_links(&span.links),
                    ])?;
                    last_resource = Some(resource);
                }
            }
            tx.commit()?;
        }
        Ok(())
    }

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

    fn trace_capped(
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
        for day_index in range.start / NANOS_PER_DAY..=last as u64 / NANOS_PER_DAY {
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
                let id = row.get::<_, i64>(0)? as u64;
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
                    let mut rows = select.query(params![*id as i64, start])?;
                    while let Some(row) = rows.next()? {
                        if cancelled() {
                            return empty();
                        }
                        count_row(&mut rows_read, max_rows)?;
                        feed_point(&mut aggregator, *id, kinds[id], row)?;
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
                let mut rows = select.query(params![id as i64, start, last as i64])?;
                while let Some(row) = rows.next()? {
                    if cancelled() {
                        return empty();
                    }
                    count_row(&mut rows_read, max_rows)?;
                    feed_point(&mut aggregator, id, kinds[&id], row)?;
                }
            }
        }
        Ok(aggregator.finish())
    }

    /// Distinct (name, kind, unit) entries with a series in `range`, ascending, at most `limit`.
    pub fn metric_names(
        &self,
        range: Range<u64>,
        limit: usize,
        cancelled: impl Fn() -> bool,
    ) -> Result<Vec<telemetry::MetricName>, Error> {
        if range.start >= range.end || limit == 0 {
            return Ok(Vec::new());
        }
        let limit_sql = i64::try_from(limit).unwrap_or(i64::MAX);
        let deadline = Deadline::new(self.statement_deadline);
        let mut names = BTreeSet::new();
        for day_index in range.start / NANOS_PER_DAY..=(range.end - 1) / NANOS_PER_DAY {
            if cancelled() {
                return Ok(Vec::new());
            }
            let _guard = lock(&self.files);
            let Some(conn) = self.open_metrics_day(day_index, &deadline)? else {
                continue;
            };
            let mut select = conn.prepare(
                "SELECT DISTINCT name, kind, monotonic, unit FROM series
                 ORDER BY name, kind, monotonic, unit LIMIT ?1",
            )?;
            let mut rows = select.query(params![limit_sql])?;
            while let Some(row) = rows.next()? {
                let kind = match (row.get::<_, i64>(1)?, row.get::<_, bool>(2)?) {
                    (KIND_GAUGE, _) => telemetry::MetricNameKind::Gauge,
                    (KIND_SUM, true) => telemetry::MetricNameKind::Counter,
                    (KIND_SUM, false) => telemetry::MetricNameKind::UpDownCounter,
                    (KIND_HISTOGRAM, _) => telemetry::MetricNameKind::Histogram,
                    _ => return Err(corrupt("kind")),
                };
                names.insert(telemetry::MetricName {
                    name: row.get(0)?,
                    kind,
                    unit: row.get(3)?,
                });
                if names.len() > limit {
                    names.pop_last();
                }
            }
        }
        Ok(names.into_iter().collect())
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
                }
                if examined_rows >= budget.rows
                    || examined_bytes >= budget.examined_bytes
                    || kept_bytes >= budget.kept_bytes
                {
                    return Ok(Page {
                        records,
                        next: Some(here),
                    });
                }
            }
        }
        Ok(Page {
            records,
            next: None,
        })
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
                    length(CAST(name AS BLOB)) + length(resource_attributes) + length(trace_id)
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
                if query.matches_span(
                    u64::try_from(row.get::<_, i64>(0)?)?,
                    u64::try_from(row.get::<_, i64>(1)?)?,
                    &row.get::<_, String>(2)?,
                    &resource,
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
                    length(CAST(name AS BLOB)) + length(resource_attributes) + length(trace_id)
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
                let candidate = query.matches_span(
                    span_start,
                    u64::try_from(row.get::<_, i64>(2)?)?,
                    &row.get::<_, String>(3)?,
                    &resource,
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
                                    next: last_returned,
                                });
                            }
                            last_returned = Some(here);
                            traces.push(summary);
                        }
                    }
                }
                // ponytail: one candidate may overshoot the budget by the size of its trace
                if work.rows >= budget.rows || work.bytes >= budget.examined_bytes {
                    return Ok(TracePage {
                        traces,
                        next: Some(here),
                    });
                }
            }
        }
        Ok(TracePage { traces, next: None })
    }
}

fn any_to_wire(value: &AnyValue) -> wire::AnyValue {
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

fn any_from_wire(value: wire::AnyValue) -> AnyValue {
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

fn encode_attributes(attributes: &[KeyValue]) -> Vec<u8> {
    wire::KeyValueList {
        values: attributes.iter().map(key_value_to_wire).collect(),
    }
    .encode_to_vec()
}

/// Sorted by key, so the order a client sent attributes in does not split a Series.
fn encode_sorted(attributes: &[KeyValue]) -> Vec<u8> {
    let mut sorted: Vec<&KeyValue> = attributes.iter().collect();
    sorted.sort_by(|a, b| a.key.cmp(&b.key));
    wire::KeyValueList {
        values: sorted.into_iter().map(key_value_to_wire).collect(),
    }
    .encode_to_vec()
}

fn encode_events(events: &[SpanEvent]) -> Vec<u8> {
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

fn encode_links(links: &[SpanLink]) -> Vec<u8> {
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

fn corrupt(what: &str) -> Error {
    std::io::Error::other(format!("corrupt metrics row: {what}")).into()
}

fn temporality_from_sql(value: i64) -> Result<Temporality, Error> {
    match value {
        0 => Ok(Temporality::Unspecified),
        1 => Ok(Temporality::Delta),
        2 => Ok(Temporality::Cumulative),
        _ => Err(corrupt("temporality")),
    }
}

/// Kind, monotonic and temporality as stored in the series row.
fn series_parts(value: &PointValue) -> (i64, bool, i64) {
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
    }
}

/// FNV-1a 64 over length-prefixed fields. Changing it orphans every stored Series, so a test pins it.
fn series_id(point: &Point, resource: &[u8], attributes: &[u8]) -> i64 {
    let (kind, monotonic, temporality) = series_parts(&point.value);
    let labels = [kind as u8, u8::from(monotonic), temporality as u8];
    let fields: [&[u8]; 5] = [
        point.name.as_bytes(),
        point.unit.as_bytes(),
        &labels,
        resource,
        attributes,
    ];
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for field in fields {
        for byte in (field.len() as u64).to_le_bytes().iter().chain(field) {
            hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash as i64
}

fn number_to_sql(number: Number) -> rusqlite::types::Value {
    use rusqlite::types::Value;
    match number {
        Number::Int(v) => Value::Integer(v),
        Number::Double(v) if v.is_nan() => Value::Null,
        Number::Double(v) => Value::Real(v),
    }
}

fn value_to_sql(value: &PointValue) -> rusqlite::types::Value {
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
    }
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

fn kind_from_sql(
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
        _ => Err(corrupt("kind")),
    }
}

/// A row of `SELECT time, start_time, flags, value FROM points`.
fn feed_point(
    aggregator: &mut Aggregator,
    id: u64,
    kind: MetricKind,
    row: &rusqlite::Row<'_>,
) -> Result<(), Error> {
    let value = read_value(kind, row.get::<_, rusqlite::types::Value>(3)?)?;
    aggregator.point(
        id,
        u64::try_from(row.get::<_, i64>(1)?)?,
        u64::try_from(row.get::<_, i64>(0)?)?,
        u32::try_from(row.get::<_, i64>(2)?)?,
        value,
    )?;
    Ok(())
}

fn read_value(kind: MetricKind, value: rusqlite::types::Value) -> Result<PointValue, Error> {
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
    })
}

fn read_point(row: &rusqlite::Row<'_>) -> Result<Point, Error> {
    let temporality = temporality_from_sql(row.get(4)?)?;
    let kind = kind_from_sql(row.get(2)?, row.get(3)?, temporality)?;
    let value = read_value(kind, row.get(10)?)?;
    Ok(Point {
        name: row.get::<_, String>(0)?.into(),
        unit: row.get::<_, String>(1)?.into(),
        resource_attributes: Arc::from(decode_attributes(&row.get::<_, Vec<u8>>(5)?)?),
        attributes: decode_attributes(&row.get::<_, Vec<u8>>(6)?)?,
        start_time_unix_nano: u64::try_from(row.get::<_, i64>(7)?)?,
        time_unix_nano: u64::try_from(row.get::<_, i64>(8)?)?,
        flags: u32::try_from(row.get::<_, i64>(9)?)?,
        value,
    })
}

/// The time window of the statement being run, shared by every connection of one read.
/// Call `arm` before each statement and each row step.
struct Deadline {
    end: Arc<Mutex<Instant>>,
    limit: Duration,
}

impl Deadline {
    fn new(limit: Duration) -> Self {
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
fn open_read_only(path: &Path, deadline: &Deadline) -> Result<Connection, Error> {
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

fn read_span(row: &rusqlite::Row<'_>) -> Result<Span, Error> {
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

fn decode_attributes(blob: &[u8]) -> Result<Vec<KeyValue>, Error> {
    Ok(wire::KeyValueList::decode(blob)?
        .values
        .into_iter()
        .map(key_value_from_wire)
        .collect())
}

fn read_record(row: &rusqlite::Row<'_>) -> Result<LogRecord, Error> {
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

fn day(time_unix_nano: u64) -> String {
    day_name(time_unix_nano / NANOS_PER_DAY)
}

fn day_name(days_since_epoch: u64) -> String {
    let (year, month, day) = civil_from_days(days_since_epoch as i64);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Day number of a `YYYY-MM-DD` file stem, `None` for anything `day_name` would not write.
fn day_index(stem: &str) -> Option<u64> {
    let bytes = stem.as_bytes();
    let shaped = bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, byte)| match i {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        });
    if !shaped {
        return None;
    }
    let part = |range: Range<usize>| stem[range].parse::<i64>().ok();
    let days = days_from_civil(part(0..4)?, part(5..7)?, part(8..10)?);
    let index = u64::try_from(days).ok()?;
    (day_name(index) == stem).then_some(index)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days_since_epoch: i64) -> (i64, i64, i64) {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;
    use std::task::{Context, Waker};
    const DAY: u64 = NANOS_PER_DAY;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tinyobserve-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn kv(key: &str, value: Option<AnyValue>) -> KeyValue {
        KeyValue {
            key: key.into(),
            value,
        }
    }

    fn attrs(service: &str) -> Arc<[KeyValue]> {
        Arc::from(vec![kv(
            "service.name",
            Some(AnyValue::String(service.into())),
        )])
    }

    fn record(time: u64, resource: &Arc<[KeyValue]>) -> LogRecord {
        LogRecord {
            time_unix_nano: time,
            observed_time_unix_nano: time + 1,
            severity_number: 9,
            severity_text: "INFO".into(),
            body: Some(AnyValue::String(format!("msg {time}"))),
            attributes: vec![kv("k", Some(AnyValue::Int(7)))],
            resource_attributes: Arc::clone(resource),
            scope_name: "scope".into(),
            scope_version: "1.0".into(),
            trace_id: vec![1; 16],
            span_id: vec![2; 8],
            flags: 1,
        }
    }

    // Written by the pre-split SqliteStore: append fixture_records() into a fresh
    // data dir, drop the store, keep only logs/1970-01-01.sqlite.
    const FIXTURE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/sqlite/logs/1970-01-01.sqlite"
    );

    // The last record holds a NaN, which breaks PartialEq; tests compare it by bytes.
    fn fixture_records() -> Vec<LogRecord> {
        let shared: Arc<[KeyValue]> = Arc::from(vec![
            kv("service.name", Some(AnyValue::String("svc".into()))),
            kv("absent", None),
            kv("empty", Some(AnyValue::Empty)),
        ]);
        let none: Arc<[KeyValue]> = Arc::from(Vec::new());
        let odd: Arc<[KeyValue]> = Arc::from(vec![kv("only", None), kv("", Some(AnyValue::Empty))]);
        let at = |time: u64, resource: &Arc<[KeyValue]>| LogRecord {
            body: None,
            attributes: Vec::new(),
            trace_id: Vec::new(),
            span_id: Vec::new(),
            flags: 0,
            ..record(time, resource)
        };
        let with_body = |time: u64, body: AnyValue| LogRecord {
            body: Some(body),
            ..at(time, &shared)
        };
        vec![
            at(1, &none),
            LogRecord {
                body: Some(AnyValue::Empty),
                attributes: vec![kv("absent", None), kv("empty", Some(AnyValue::Empty))],
                ..at(2, &odd)
            },
            with_body(
                3,
                AnyValue::String("h\u{e9}llo \u{4e16}\u{754c} \u{1f600}".into()),
            ),
            with_body(4, AnyValue::Bool(true)),
            with_body(5, AnyValue::Int(i64::MIN)),
            with_body(6, AnyValue::Double(-0.0)),
            with_body(7, AnyValue::Double(f64::INFINITY)),
            with_body(8, AnyValue::Bytes(vec![0xFF, 0x00, 0x80])),
            with_body(
                9,
                AnyValue::Array(vec![
                    AnyValue::Empty,
                    AnyValue::KeyValueList(vec![kv("k", Some(AnyValue::Int(1)))]),
                ]),
            ),
            with_body(
                10,
                AnyValue::KeyValueList(vec![
                    kv("absent", None),
                    kv("empty", Some(AnyValue::Empty)),
                    kv("array", Some(AnyValue::Array(vec![AnyValue::Bool(false)]))),
                ]),
            ),
            LogRecord {
                attributes: vec![
                    kv("s", Some(AnyValue::String("v".into()))),
                    kv("b", Some(AnyValue::Bool(false))),
                    kv("i", Some(AnyValue::Int(i64::MAX))),
                    kv("d", Some(AnyValue::Double(1.5))),
                    kv("a", Some(AnyValue::Array(Vec::new()))),
                    kv("l", Some(AnyValue::KeyValueList(Vec::new()))),
                    kv("y", Some(AnyValue::Bytes(Vec::new()))),
                ],
                trace_id: vec![0xAB; 16],
                span_id: vec![0xCD; 8],
                flags: 0xFFFF_FFFF,
                ..at(11, &shared)
            },
            with_body(12, AnyValue::Double(f64::NAN)),
        ]
    }

    fn blobs(record: &LogRecord) -> [Vec<u8>; 3] {
        [
            record
                .body
                .as_ref()
                .map(|body| any_to_wire(body).encode_to_vec())
                .unwrap_or_default(),
            encode_attributes(&record.attributes),
            encode_attributes(&record.resource_attributes),
        ]
    }

    fn raw_rows(path: &Path) -> Vec<Vec<rusqlite::types::Value>> {
        let conn = Connection::open(path).unwrap();
        let mut select = conn.prepare("SELECT * FROM logs ORDER BY rowid").unwrap();
        let columns = select.column_count();
        select
            .query_map([], |row| (0..columns).map(|i| row.get(i)).collect())
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[test]
    fn fixture_reads_every_row() {
        let dir = temp_dir("fixture_read");
        fs::create_dir_all(dir.join("logs")).unwrap();
        fs::copy(FIXTURE, dir.join("logs/1970-01-01.sqlite")).unwrap();

        let found = SqliteStore::open(&dir).unwrap().scan(0..DAY).unwrap();
        let expected = fixture_records();
        assert_eq!(found.len(), expected.len());
        let last = expected.len() - 1;
        assert_eq!(found[..last], expected[..last]);
        for (found, expected) in found.iter().zip(&expected) {
            assert_eq!(blobs(found), blobs(expected));
        }
    }

    #[test]
    fn writing_matches_the_fixture_bytes() {
        let dir = temp_dir("fixture_write");
        let mut store = SqliteStore::open(&dir).unwrap();
        store.append(&fixture_records()).unwrap();
        drop(store);

        let copy = temp_dir("fixture_copy");
        fs::create_dir_all(&copy).unwrap();
        let copy = copy.join("fixture.sqlite");
        fs::copy(FIXTURE, &copy).unwrap();

        assert_eq!(
            raw_rows(&dir.join("logs/1970-01-01.sqlite")),
            raw_rows(&copy)
        );
    }

    #[test]
    fn day_names() {
        assert_eq!(day(0), "1970-01-01");
        assert_eq!(day(951_782_400_000_000_000), "2000-02-29");
        assert_eq!(day(1_795_910_400_000_000_000), "2026-11-29");
    }

    #[test]
    fn append_then_scan_filters_by_range() {
        let dir = temp_dir("append_scan");
        let mut store = SqliteStore::open(&dir).unwrap();
        let resource = attrs("svc");
        let records: Vec<_> = [10, 20, 30].map(|t| record(t, &resource)).to_vec();
        store.append(&records).unwrap();

        assert_eq!(store.scan(0..100).unwrap(), records);
        assert_eq!(store.scan(15..30).unwrap(), records[1..2]);
    }

    #[test]
    fn reopened_store_finds_everything() {
        let dir = temp_dir("reopen");
        let resource = attrs("svc");
        let records: Vec<_> = [10, 20].map(|t| record(t, &resource)).to_vec();
        let mut store = SqliteStore::open(&dir).unwrap();
        store.append(&records).unwrap();
        drop(store);

        let store = SqliteStore::open(&dir).unwrap();
        assert_eq!(store.scan(0..100).unwrap(), records);
    }

    #[test]
    fn batch_across_midnight_writes_two_files() {
        let dir = temp_dir("midnight");
        let mut store = SqliteStore::open(&dir).unwrap();
        let resource = attrs("svc");
        let records = vec![record(DAY, &resource), record(DAY - 1, &resource)];
        store.append(&records).unwrap();

        assert!(dir.join("logs/1970-01-01.sqlite").exists());
        assert!(dir.join("logs/1970-01-02.sqlite").exists());
        let found = store.scan(0..2 * DAY).unwrap();
        let times: Vec<_> = found.iter().map(|r| r.time_unix_nano).collect();
        assert_eq!(times, [DAY - 1, DAY]);
    }

    #[test]
    fn scan_of_missing_days_is_empty_and_creates_nothing() {
        let dir = temp_dir("missing");
        let store = SqliteStore::open(&dir).unwrap();
        assert!(store.scan(0..3 * DAY).unwrap().is_empty());
        assert_eq!(fs::read_dir(dir.join("logs")).unwrap().count(), 0);
    }

    #[test]
    fn rows_share_decoded_resource_attributes() {
        let dir = temp_dir("resource");
        let mut store = SqliteStore::open(&dir).unwrap();
        let resource = attrs("svc");
        store
            .append(&[record(1, &resource), record(2, &resource)])
            .unwrap();

        let found = store.scan(0..10).unwrap();
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|r| r.resource_attributes == resource));
    }

    #[test]
    fn failure_while_opening_stores_nothing() {
        let dir = temp_dir("preopen");
        let mut store = SqliteStore::open(&dir).unwrap();
        fs::create_dir(dir.join("logs/1970-01-02.sqlite")).unwrap();
        let resource = attrs("svc");

        let result = store.append(&[record(1, &resource), record(DAY + 1, &resource)]);
        assert!(result.is_err());

        let first = dir.join("logs/1970-01-01.sqlite");
        if first.exists() {
            let rows: i64 = Connection::open(first)
                .unwrap()
                .query_row("SELECT count(*) FROM logs", [], |row| row.get(0))
                .unwrap();
            assert_eq!(rows, 0);
        }
    }

    fn block_on<T>(future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn dead_writer_is_unavailable() {
        let (jobs, queue) = mpsc::channel(1);
        drop(queue);
        let (reads, _) = mpsc::channel(1);
        let store = SqliteLogStore {
            jobs,
            reads,
            data_dir: Arc::from(Path::new(".")),
        };
        let resource = attrs("svc");
        let result = block_on(telemetry::LogStore::append(
            &store,
            vec![record(1, &resource)],
        ));
        assert!(matches!(result, Err(telemetry::Error::StorageUnavailable)));
        block_on(store.writer_stopped());
    }

    #[test]
    fn live_threads_are_not_reported_stopped() {
        let (jobs, _jobs_queue) = mpsc::channel(1);
        let (reads, _read_queue) = mpsc::channel(1);
        let store = SqliteLogStore {
            jobs,
            reads,
            data_dir: Arc::from(Path::new(".")),
        };
        let mut cx = Context::from_waker(Waker::noop());
        assert!(
            std::pin::pin!(store.writer_stopped())
                .poll(&mut cx)
                .is_pending()
        );
        assert!(
            std::pin::pin!(store.reader_stopped())
                .poll(&mut cx)
                .is_pending()
        );
    }

    #[test]
    fn reply_write_stops_at_the_threshold() {
        let fail = || Err(Error::Io(std::io::Error::other("x")));
        let mut failures = 0;
        let mut run = |result| {
            let (reply, mut receiver) = oneshot::channel();
            let keep_going = reply_write(result, &mut failures, reply);
            (keep_going, receiver.try_recv().unwrap())
        };
        for _ in 1..MAX_WRITE_FAILURES - 1 {
            let (keep_going, reply) = run(fail());
            assert!(keep_going && reply.is_err());
        }
        let (keep_going, reply) = run(Ok(()));
        assert!(keep_going && reply.is_ok());
        for _ in 1..MAX_WRITE_FAILURES {
            let (keep_going, reply) = run(fail());
            assert!(keep_going && reply.is_err());
        }
        let (keep_going, reply) = run(fail());
        assert!(!keep_going && reply.is_err());
    }

    fn poison(severity_text: &str, time: u64) -> LogRecord {
        LogRecord {
            severity_text: severity_text.into(),
            ..record(time, &attrs("svc"))
        }
    }

    fn stored_times(dir: &Path) -> Vec<u64> {
        let reader = SqliteStore::open(dir).unwrap();
        pages(&reader, &query(0, 100), 10)
            .into_iter()
            .flat_map(|page| page.records)
            .map(|record| record.time_unix_nano)
            .collect()
    }

    #[test]
    fn failing_writes_stop_the_writer() {
        let dir = temp_dir("failing_writes");
        let store = SqliteLogStore::start(&dir).unwrap();
        block_on(telemetry::LogStore::append(&store, vec![poison("INFO", 1)])).unwrap();
        for time in 2..2 + MAX_WRITE_FAILURES as u64 {
            let result = block_on(telemetry::LogStore::append(
                &store,
                vec![poison(FAIL_WRITE, time)],
            ));
            let err = result.unwrap_err();
            assert!(matches!(err, telemetry::Error::WriteFailed(_)));
            let source = std::error::Error::source(&err).unwrap();
            assert!(matches!(source.downcast_ref::<Error>(), Some(Error::Io(_))));
        }
        block_on(store.writer_stopped());
        let result = block_on(telemetry::LogStore::append(
            &store,
            vec![poison("INFO", 50)],
        ));
        assert!(matches!(result, Err(telemetry::Error::StorageUnavailable)));
        assert_eq!(stored_times(&dir), [1]);
    }

    #[test]
    fn panicking_writer_stops_and_never_acknowledges() {
        let dir = temp_dir("panicking_writer");
        let store = SqliteLogStore::start(&dir).unwrap();
        block_on(telemetry::LogStore::append(&store, vec![poison("INFO", 1)])).unwrap();
        let result = block_on(telemetry::LogStore::append(
            &store,
            vec![poison(PANIC_WRITER, 2)],
        ));
        assert!(matches!(result, Err(telemetry::Error::WriteFailed(_))));
        block_on(store.writer_stopped());
        assert_eq!(stored_times(&dir), [1]);
    }

    fn scan_all(store: &SqliteLogStore) -> Result<Page, QueryError> {
        block_on(telemetry::LogStore::scan(store, query(0, 100), 10, None))
    }

    #[test]
    fn dead_reader_is_unavailable() {
        let (jobs, _) = mpsc::channel(1);
        let (reads, queue) = mpsc::channel(1);
        drop(queue);
        let store = SqliteLogStore {
            jobs,
            reads,
            data_dir: Arc::from(Path::new(".")),
        };
        assert!(matches!(
            scan_all(&store),
            Err(QueryError::StorageUnavailable)
        ));
        block_on(store.reader_stopped());
    }

    #[test]
    fn full_reader_queue_is_unavailable() {
        let (jobs, _) = mpsc::channel(1);
        let (reads, _queue) = mpsc::channel(1);
        let (reply, _) = oneshot::channel();
        reads
            .try_send(Read::Logs(query(0, 100), 1, None, reply))
            .unwrap();
        let store = SqliteLogStore {
            jobs,
            reads,
            data_dir: Arc::from(Path::new(".")),
        };
        assert!(matches!(
            scan_all(&store),
            Err(QueryError::StorageUnavailable)
        ));
    }

    #[test]
    fn scan_round_trips_through_the_reader_thread() {
        let dir = temp_dir("scan_round_trip");
        let store = SqliteLogStore::start(&dir).unwrap();
        let records: Vec<_> = [10, 20, 30].map(|t| record(t, &attrs("svc"))).to_vec();
        block_on(telemetry::LogStore::append(&store, records.clone())).unwrap();

        let page = scan_all(&store).unwrap();
        let mut expected = records;
        expected.reverse();
        assert_eq!(page.records, expected);
        assert!(page.next.is_none());
    }

    #[test]
    fn scan_returns_a_record_stamped_i64_max() {
        let dir = temp_dir("scan_i64_max");
        let store = SqliteLogStore::start(&dir).unwrap();
        let max = i64::MAX as u64;
        let stamped = LogRecord {
            observed_time_unix_nano: 0,
            ..record(max, &attrs("svc"))
        };
        block_on(telemetry::LogStore::append(&store, vec![stamped])).unwrap();

        let page = block_on(telemetry::LogStore::scan(
            &store,
            query(max - DAY, max + 1),
            10,
            None,
        ))
        .unwrap();
        assert_eq!(page.records.len(), 1);
    }

    #[test]
    fn abandoned_scan_does_not_block_a_later_one() {
        let dir = temp_dir("scan_abandoned");
        let store = SqliteLogStore::start(&dir).unwrap();
        block_on(telemetry::LogStore::append(
            &store,
            vec![record(10, &attrs("svc"))],
        ))
        .unwrap();

        let mut abandoned = Box::pin(telemetry::LogStore::scan(&store, query(0, 100), 10, None));
        let _ = abandoned
            .as_mut()
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
        drop(abandoned);

        assert_eq!(scan_all(&store).unwrap().records.len(), 1);
    }

    #[test]
    fn write_error_is_reported() {
        let dir = temp_dir("write_error");
        let store = SqliteLogStore::start(&dir).unwrap();
        fs::create_dir(dir.join("logs/1970-01-01.sqlite")).unwrap();
        let resource = attrs("svc");
        let result = block_on(telemetry::LogStore::append(
            &store,
            vec![record(1, &resource)],
        ));
        let err = result.unwrap_err();
        assert!(matches!(err, telemetry::Error::WriteFailed(_)));
        let source = std::error::Error::source(&err).unwrap();
        assert!(matches!(
            source.downcast_ref::<Error>(),
            Some(Error::Sqlite(_))
        ));
    }

    #[test]
    fn a_read_error_keeps_its_cause() {
        let dir = temp_dir("read_error");
        let store = SqliteLogStore::start(&dir).unwrap();
        fs::create_dir(dir.join("logs/1970-01-01.sqlite")).unwrap();
        let err = scan_all(&store).unwrap_err();
        assert!(matches!(err, QueryError::ReadFailed(_)));
        let source = std::error::Error::source(&err).unwrap();
        assert!(matches!(
            source.downcast_ref::<Error>(),
            Some(Error::Sqlite(_))
        ));
    }

    #[test]
    fn query_error_keeps_the_cause() {
        let err = query_error(Error::Io(std::io::Error::other("disk gone")));
        assert!(matches!(err, QueryError::ReadFailed(_)));
        let source = std::error::Error::source(&err).unwrap();
        assert!(matches!(source.downcast_ref::<Error>(), Some(Error::Io(_))));
    }

    fn tagged(time: u64, tag: &str) -> LogRecord {
        LogRecord {
            severity_text: tag.into(),
            ..record(time, &attrs("svc"))
        }
    }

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

    fn pages(store: &SqliteStore, query: &Query, limit: usize) -> Vec<Page> {
        pages_with(store, query, limit, DEFAULT_BUDGET)
    }

    fn pages_with(store: &SqliteStore, query: &Query, limit: usize, budget: Budget) -> Vec<Page> {
        let mut out = Vec::new();
        let mut after = None;
        loop {
            let page = store.search(query, limit, after, budget, || false).unwrap();
            after = page.next;
            out.push(page);
            if after.is_none() {
                return out;
            }
            assert!(out.len() < 100, "paging did not end");
        }
    }

    fn tags(pages: &[Page]) -> Vec<String> {
        pages
            .iter()
            .flat_map(|page| &page.records)
            .map(|record| record.severity_text.clone())
            .collect()
    }

    fn times(pages: &[Page]) -> Vec<u64> {
        pages
            .iter()
            .flat_map(|page| &page.records)
            .map(|record| record.time_unix_nano)
            .collect()
    }

    #[test]
    fn search_pages_newest_first() {
        let dir = temp_dir("search_pages");
        let mut store = SqliteStore::open(&dir).unwrap();
        let records: Vec<_> = [10, 20, 30, 40, 50]
            .map(|t| record(t, &attrs("svc")))
            .to_vec();
        store.append(&records).unwrap();

        let found = pages(&store, &query(0, 100), 2);
        let sizes: Vec<_> = found.iter().map(|page| page.records.len()).collect();
        assert_eq!(sizes, [2, 2, 1]);
        assert!(found[2].next.is_none());
        let all: Vec<_> = found.into_iter().flat_map(|page| page.records).collect();
        let mut expected = records;
        expected.reverse();
        assert_eq!(all, expected);
    }

    #[test]
    fn equal_times_page_without_gaps_or_duplicates() {
        let dir = temp_dir("search_equal");
        let mut store = SqliteStore::open(&dir).unwrap();
        let records: Vec<_> = ["a", "b", "c", "d", "e"]
            .map(|tag| tagged(10, tag))
            .to_vec();
        store.append(&records).unwrap();

        let found = pages(&store, &query(0, 100), 2);
        assert_eq!(tags(&found), ["e", "d", "c", "b", "a"]);
    }

    #[test]
    fn paging_across_a_day_boundary_has_no_gaps() {
        let dir = temp_dir("search_boundary");
        let mut store = SqliteStore::open(&dir).unwrap();
        let records: Vec<_> = [DAY - 2, DAY - 1, DAY, DAY + 1, DAY + 2]
            .map(|t| record(t, &attrs("svc")))
            .to_vec();
        store.append(&records).unwrap();

        for limit in [2, 3] {
            let found = pages(&store, &query(0, 2 * DAY), limit);
            assert_eq!(times(&found), [DAY + 2, DAY + 1, DAY, DAY - 1, DAY - 2]);
        }
    }

    #[test]
    fn search_covers_every_day_in_range() {
        let dir = temp_dir("search_days");
        let mut store = SqliteStore::open(&dir).unwrap();
        store
            .append(&[record(5, &attrs("svc")), record(2 * DAY + 5, &attrs("svc"))])
            .unwrap();

        let found = pages(&store, &query(0, 3 * DAY), 10);
        assert_eq!(times(&found), [2 * DAY + 5, 5]);
        assert!(!dir.join("logs/1970-01-02.sqlite").exists());
    }

    #[test]
    fn search_filters() {
        let dir = temp_dir("search_filters");
        let mut store = SqliteStore::open(&dir).unwrap();
        let mut records: Vec<_> = [1, 2, 3, 4].map(|t| tagged(t, "x")).to_vec();
        records[0].severity_number = 5;
        records[1].severity_number = 9;
        records[2].severity_number = 13;
        records[3].severity_number = 13;
        records[3].attributes = vec![kv("k", Some(AnyValue::Int(8)))];
        store.append(&records).unwrap();

        let severe = Query {
            min_severity_number: Some(9),
            ..query(0, 100)
        };
        assert_eq!(times(&pages(&store, &severe, 10)), [4, 3, 2]);

        let both = Query {
            attributes: vec![("k".into(), AnyValue::Int(8))],
            ..severe
        };
        assert_eq!(times(&pages(&store, &both, 10)), [4]);
    }

    #[test]
    fn filter_rejecting_rows_between_pages_has_no_gaps() {
        let dir = temp_dir("search_gaps");
        let mut store = SqliteStore::open(&dir).unwrap();
        let records: Vec<_> = (1..=6)
            .map(|t| LogRecord {
                attributes: vec![kv("even", Some(AnyValue::Bool(t % 2 == 0)))],
                ..tagged(t, "x")
            })
            .collect();
        store.append(&records).unwrap();

        let even = Query {
            attributes: vec![("even".into(), AnyValue::Bool(true))],
            ..query(0, 100)
        };
        let found = pages(&store, &even, 1);
        assert_eq!(times(&found), [6, 4, 2]);
        assert!(found.last().unwrap().next.is_none());
    }

    const UNLIMITED: Budget = Budget {
        rows: usize::MAX,
        examined_bytes: usize::MAX,
        kept_bytes: usize::MAX,
    };

    fn store_with(name: &str, times: impl IntoIterator<Item = u64>) -> SqliteStore {
        let mut store = SqliteStore::open(&temp_dir(name)).unwrap();
        let records: Vec<_> = times.into_iter().map(|t| tagged(t, "x")).collect();
        store.append(&records).unwrap();
        store
    }

    #[test]
    fn rows_budget_returns_a_cursor_with_an_empty_page() {
        let store = store_with("budget_rows", 1..=6);
        let only_one = Query {
            text: Some("msg 1".into()),
            ..query(0, 100)
        };
        let budget = Budget {
            rows: 2,
            ..UNLIMITED
        };

        let found = pages_with(&store, &only_one, 10, budget);
        assert!(found[0].records.is_empty());
        assert!(found[0].next.is_some());
        assert_eq!(times(&found), [1]);
    }

    #[test]
    fn filter_rejecting_rows_between_pages_has_no_gaps_under_a_row_budget() {
        let dir = temp_dir("budget_gaps");
        let mut store = SqliteStore::open(&dir).unwrap();
        let records: Vec<_> = (1..=7)
            .map(|t| LogRecord {
                attributes: vec![kv("even", Some(AnyValue::Bool(t % 2 == 0)))],
                ..tagged(t, "x")
            })
            .collect();
        store.append(&records).unwrap();
        let even = Query {
            attributes: vec![("even".into(), AnyValue::Bool(true))],
            ..query(0, 100)
        };
        let budget = Budget {
            rows: 2,
            ..UNLIMITED
        };

        for limit in [1, 2, 10] {
            let found = pages_with(&store, &even, limit, budget);
            assert_eq!(times(&found), [6, 4, 2]);
        }
    }

    #[test]
    fn examined_bytes_budget_ends_the_page() {
        let store = store_with("budget_examined", 1..=3);
        let budget = Budget {
            examined_bytes: 1,
            ..UNLIMITED
        };

        let found = pages_with(&store, &query(0, 100), 10, budget);
        assert_eq!(found[0].records.len(), 1);
        assert!(found[0].next.is_some());
        assert_eq!(times(&found), [3, 2, 1]);
    }

    #[test]
    fn kept_bytes_budget_ends_the_page_early() {
        let store = store_with("budget_kept", 1..=3);
        let budget = Budget {
            kept_bytes: 1,
            ..UNLIMITED
        };

        let found = pages_with(&store, &query(0, 100), 10, budget);
        assert!(found.iter().take(3).all(|page| page.records.len() == 1));
        assert!(found[0].next.is_some());
        assert_eq!(times(&found), [3, 2, 1]);
    }

    #[test]
    fn oversized_record_still_progresses() {
        let dir = temp_dir("budget_oversized");
        let mut store = SqliteStore::open(&dir).unwrap();
        let big = LogRecord {
            body: Some(AnyValue::String("x".repeat(1000))),
            ..tagged(2, "x")
        };
        store.append(&[tagged(1, "x"), big]).unwrap();
        let budget = Budget {
            kept_bytes: 10,
            ..UNLIMITED
        };

        let found = pages_with(&store, &query(0, 100), 10, budget);
        assert_eq!(found[0].records.len(), 1);
        assert_eq!(times(&found), [2, 1]);
    }

    #[test]
    fn default_budget_returns_a_small_range_in_one_page() {
        let store = store_with("budget_default", 1..=5);
        let found = pages(&store, &query(0, 100), 10);
        assert_eq!(found.len(), 1);
        assert_eq!(times(&found), [5, 4, 3, 2, 1]);
    }

    #[test]
    fn search_reads_the_closed_fixture_read_only() {
        let dir = temp_dir("search_fixture");
        fs::create_dir_all(dir.join("logs")).unwrap();
        fs::copy(FIXTURE, dir.join("logs/1970-01-01.sqlite")).unwrap();
        assert!(!dir.join("logs/1970-01-01.sqlite-wal").exists());

        let store = SqliteStore::open(&dir).unwrap();
        let found = pages(&store, &query(0, DAY), 100);
        assert_eq!(times(&found), (1..=12).rev().collect::<Vec<u64>>());
    }

    #[test]
    fn search_reads_while_the_writer_holds_the_file() {
        let dir = temp_dir("search_concurrent");
        let mut writer = SqliteStore::open(&dir).unwrap();
        writer
            .append(&[record(1, &attrs("svc")), record(2, &attrs("svc"))])
            .unwrap();

        let reader = SqliteStore::open(&dir).unwrap();
        assert_eq!(times(&pages(&reader, &query(0, 100), 10)), [2, 1]);
        writer.append(&[record(3, &attrs("svc"))]).unwrap();
        assert_eq!(times(&pages(&reader, &query(0, 100), 10)), [3, 2, 1]);
    }

    #[test]
    fn search_never_writes() {
        let dir = temp_dir("search_readonly");
        let mut store = SqliteStore::open(&dir).unwrap();
        store.append(&[record(1, &attrs("svc"))]).unwrap();
        drop(store);
        let path = dir.join("logs/1970-01-01.sqlite");
        let before = fs::metadata(&path).unwrap();

        let store = SqliteStore::open(&dir).unwrap();
        assert_eq!(pages(&store, &query(0, 100), 10)[0].records.len(), 1);
        let after = fs::metadata(&path).unwrap();
        assert_eq!(before.len(), after.len());
        assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    }

    #[test]
    fn search_finds_a_record_stamped_i64_max() {
        let dir = temp_dir("search_max");
        let mut store = SqliteStore::open(&dir).unwrap();
        let max = i64::MAX as u64;
        store
            .append(&[
                LogRecord {
                    observed_time_unix_nano: 0,
                    ..record(max, &attrs("svc"))
                },
                record(1, &attrs("svc")),
            ])
            .unwrap();

        let found = pages(&store, &query(0, u64::MAX), 1);
        assert_eq!(times(&found), [max, 1]);
    }

    #[test]
    fn cancelled_search_returns_early() {
        let dir = temp_dir("search_cancel");
        let mut store = SqliteStore::open(&dir).unwrap();
        let records: Vec<_> = (1..=10).map(|t| record(t, &attrs("svc"))).collect();
        store.append(&records).unwrap();

        let calls = std::cell::Cell::new(0);
        let page = store
            .search(&query(0, 100), 100, None, DEFAULT_BUDGET, || {
                calls.set(calls.get() + 1);
                calls.get() > 3
            })
            .unwrap();
        assert!(page.records.is_empty());
        assert!(page.next.is_none());
        assert_eq!(calls.get(), 4);
    }

    fn logs_dir(store: &SqliteStore) -> PathBuf {
        store.root.join("logs")
    }

    fn put(dir: &Path, file: &str) {
        fs::write(dir.join(file), b"x").unwrap();
    }

    fn put_days(dir: &Path, days: &[u64]) {
        for index in days {
            put(dir, &format!("{}.sqlite", day_name(*index)));
        }
    }

    fn mains(dir: &Path) -> Vec<u64> {
        let mut found: Vec<u64> = fs::read_dir(dir)
            .unwrap()
            .filter_map(|entry| {
                let name = entry.unwrap().file_name().into_string().unwrap();
                day_index(name.strip_suffix(".sqlite")?)
            })
            .collect();
        found.sort();
        found
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut found: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        found.sort();
        found
    }

    fn drop_logs(store: &mut SqliteStore, cutoff: u64, now: u64) -> Dropped {
        store.drop_before(Signal::Logs, cutoff, now).unwrap()
    }

    #[test]
    fn day_index_round_trips() {
        assert_eq!(day_index("1970-01-01"), Some(0));
        for index in [1, 59, 11_016, 20_000, 2_932_896] {
            assert_eq!(day_index(&day_name(index)), Some(index));
        }
    }

    #[test]
    fn day_index_rejects_everything_else() {
        for stem in [
            "",
            "1969-12-31",
            "2026-13-01",
            "2026-02-30",
            "2026-00-10",
            "1970-1-01",
            "1970-01-011",
            "+970-01-01",
            "1970/01/01",
            "\u{ff11}970-01-01",
            "1970-01-01 ",
        ] {
            assert_eq!(day_index(stem), None, "{stem}");
        }
    }

    #[test]
    fn drop_boundary_is_the_cutoff_day() {
        let mut store = SqliteStore::open(&temp_dir("drop_boundary")).unwrap();
        let dir = logs_dir(&store);
        put_days(&dir, &[0, 1, 2, 3, 4, 5, 10]);
        assert_eq!(drop_logs(&mut store, 3 * DAY, 10 * DAY), Dropped::Days(3));
        assert_eq!(mains(&dir), [3, 4, 5, 10]);
        assert_eq!(
            drop_logs(&mut store, 4 * DAY - 1, 10 * DAY),
            Dropped::Days(0)
        );
        assert_eq!(mains(&dir), [3, 4, 5, 10]);
        assert_eq!(drop_logs(&mut store, 4 * DAY, 10 * DAY), Dropped::Days(1));
        assert_eq!(mains(&dir), [4, 5, 10]);
    }

    #[test]
    fn partial_expiry_keeps_the_rest() {
        let mut store = SqliteStore::open(&temp_dir("drop_partial")).unwrap();
        let dir = logs_dir(&store);
        put_days(&dir, &[0, 8, 9, 10]);
        assert_eq!(drop_logs(&mut store, 5 * DAY, 10 * DAY), Dropped::Days(1));
        assert_eq!(mains(&dir), [8, 9, 10]);
    }

    #[test]
    fn all_expired_is_refused_and_deletes_nothing() {
        let mut store = SqliteStore::open(&temp_dir("drop_refused")).unwrap();
        let dir = logs_dir(&store);
        put_days(&dir, &[0, 1, 2]);
        put(&dir, "1970-01-01.sqlite-wal");
        assert_eq!(
            drop_logs(&mut store, 100 * DAY, 200 * DAY),
            Dropped::Refused
        );
        assert_eq!(mains(&dir), [0, 1, 2]);
        assert!(dir.join("1970-01-01.sqlite-wal").exists());
    }

    #[test]
    fn future_stray_does_not_shield_stale_days() {
        let mut store = SqliteStore::open(&temp_dir("drop_future_shield")).unwrap();
        let dir = logs_dir(&store);
        put_days(&dir, &[0, 1, 500]);
        assert_eq!(
            drop_logs(&mut store, 100 * DAY, 200 * DAY),
            Dropped::Refused
        );
        assert_eq!(mains(&dir), [0, 1, 500]);
    }

    #[test]
    fn future_stray_is_never_deleted() {
        let mut store = SqliteStore::open(&temp_dir("drop_future_kept")).unwrap();
        let dir = logs_dir(&store);
        put_days(&dir, &[0, 1, 200, 500]);
        assert_eq!(
            drop_logs(&mut store, 100 * DAY, 200 * DAY),
            Dropped::Days(2)
        );
        assert_eq!(mains(&dir), [200, 500]);
    }

    #[test]
    fn sidecars_of_an_expired_day_go_with_it() {
        let mut store = SqliteStore::open(&temp_dir("drop_sidecars")).unwrap();
        let dir = logs_dir(&store);
        put_days(&dir, &[0, 10]);
        for ext in SIDECAR_EXTS {
            put(&dir, &format!("1970-01-01.{ext}"));
        }
        assert_eq!(drop_logs(&mut store, 5 * DAY, 10 * DAY), Dropped::Days(1));
        assert_eq!(names(&dir), ["1970-01-11.sqlite"]);
    }

    #[test]
    fn orphan_sidecars_are_cleaned_when_other_days_remain() {
        let mut store = SqliteStore::open(&temp_dir("drop_orphans")).unwrap();
        let dir = logs_dir(&store);
        put_days(&dir, &[10]);
        put(&dir, "1970-01-01.sqlite-wal");
        put(&dir, "1970-01-01.sqlite-shm");
        assert_eq!(drop_logs(&mut store, 5 * DAY, 10 * DAY), Dropped::Days(1));
        assert_eq!(names(&dir), ["1970-01-11.sqlite"]);
    }

    #[test]
    fn orphans_alone_are_cleaned_not_refused() {
        let mut store = SqliteStore::open(&temp_dir("drop_orphans_alone")).unwrap();
        let dir = logs_dir(&store);
        put(&dir, "1970-01-01.sqlite-journal");
        assert_eq!(drop_logs(&mut store, 5 * DAY, 10 * DAY), Dropped::Days(1));
        assert!(names(&dir).is_empty());
    }

    #[test]
    fn files_not_owned_are_untouched() {
        let mut store = SqliteStore::open(&temp_dir("drop_not_owned")).unwrap();
        let dir = logs_dir(&store);
        put_days(&dir, &[0, 10]);
        for file in [
            "notes.txt",
            "2026-13-01.sqlite",
            "1970-1-01.sqlite",
            "x.sqlite.bak",
            "1970-01-01.sqlite.bak",
        ] {
            put(&dir, file);
        }
        fs::create_dir(dir.join("1970-01-02.sqlite")).unwrap();
        #[cfg(unix)]
        {
            put(&dir, "target.bin");
            std::os::unix::fs::symlink(dir.join("target.bin"), dir.join("1970-01-03.sqlite"))
                .unwrap();
        }
        let mut expected = names(&dir);
        expected.retain(|name| name != "1970-01-01.sqlite");
        assert_eq!(drop_logs(&mut store, 5 * DAY, 10 * DAY), Dropped::Days(1));
        assert_eq!(names(&dir), expected);
        assert!(dir.join("1970-01-02.sqlite").is_dir());
    }

    #[test]
    fn owned_sidecar_beside_a_symlinked_main_is_removed_alone() {
        let mut store = SqliteStore::open(&temp_dir("drop_symlink_main")).unwrap();
        let dir = logs_dir(&store);
        put_days(&dir, &[10]);
        put(&dir, "1970-01-01.sqlite-wal");
        #[cfg(unix)]
        {
            put(&dir, "target.bin");
            std::os::unix::fs::symlink(dir.join("target.bin"), dir.join("1970-01-01.sqlite"))
                .unwrap();
        }
        assert_eq!(drop_logs(&mut store, 5 * DAY, 10 * DAY), Dropped::Days(1));
        assert!(!dir.join("1970-01-01.sqlite-wal").exists());
        #[cfg(unix)]
        assert!(
            fs::symlink_metadata(dir.join("1970-01-01.sqlite"))
                .unwrap()
                .is_symlink()
        );
    }

    #[test]
    fn owned_sidecar_beside_a_main_directory_is_removed_alone() {
        let mut store = SqliteStore::open(&temp_dir("drop_dir_main")).unwrap();
        let dir = logs_dir(&store);
        put_days(&dir, &[10]);
        put(&dir, "1970-01-01.sqlite-wal");
        fs::create_dir(dir.join("1970-01-01.sqlite")).unwrap();
        assert_eq!(drop_logs(&mut store, 5 * DAY, 10 * DAY), Dropped::Days(1));
        assert!(!dir.join("1970-01-01.sqlite-wal").exists());
        assert!(dir.join("1970-01-01.sqlite").is_dir());
    }

    #[test]
    fn absent_signal_dir_is_left_absent() {
        let root = temp_dir("drop_absent");
        let mut store = SqliteStore::open(&root).unwrap();
        fs::remove_dir(root.join("traces")).unwrap();
        let dropped = store
            .drop_before(Signal::Traces, 5 * DAY, 10 * DAY)
            .unwrap();
        assert_eq!(dropped, Dropped::Days(0));
        assert!(!root.join("traces").exists());
    }

    #[test]
    fn open_creates_the_traces_directory() {
        let root = temp_dir("open_traces_dir");
        SqliteStore::open(&root).unwrap();
        assert!(root.join("traces").is_dir());
    }

    #[test]
    fn open_creates_the_metrics_directory() {
        let root = temp_dir("open_metrics_dir");
        SqliteStore::open(&root).unwrap();
        assert!(root.join("metrics").is_dir());
    }

    #[test]
    fn dropping_twice_is_idempotent() {
        let mut store = SqliteStore::open(&temp_dir("drop_idempotent")).unwrap();
        let dir = logs_dir(&store);
        put_days(&dir, &[0, 1, 10]);
        assert_eq!(drop_logs(&mut store, 5 * DAY, 10 * DAY), Dropped::Days(2));
        assert_eq!(drop_logs(&mut store, 5 * DAY, 10 * DAY), Dropped::Days(0));
        assert_eq!(mains(&dir), [10]);
    }

    #[test]
    fn dropped_day_is_written_fresh_after_eviction() {
        let mut store = SqliteStore::open(&temp_dir("drop_evict")).unwrap();
        let dir = logs_dir(&store);
        let resource = attrs("svc");
        store.append(&[record(10, &resource)]).unwrap();
        put_days(&dir, &[10]);
        assert_eq!(drop_logs(&mut store, 5 * DAY, 10 * DAY), Dropped::Days(1));
        store.append(&[record(20, &resource)]).unwrap();
        assert_eq!(store.scan(0..100).unwrap(), [record(20, &resource)]);
    }

    #[test]
    fn stale_sidecars_are_cleared_before_a_day_is_recreated() {
        let mut store = SqliteStore::open(&temp_dir("stale_wal")).unwrap();
        let dir = logs_dir(&store);
        put(&dir, "1970-01-01.sqlite-wal");
        fs::write(dir.join("1970-01-01.sqlite-shm"), b"garbage garbage").unwrap();
        fs::write(dir.join("1970-01-01.sqlite-wal"), b"garbage garbage").unwrap();
        let resource = attrs("svc");
        store.append(&[record(10, &resource)]).unwrap();
        assert_eq!(store.scan(0..100).unwrap(), [record(10, &resource)]);
        let wal = fs::read(dir.join("1970-01-01.sqlite-wal")).unwrap();
        assert!(!wal.windows(7).any(|window| window == b"garbage"));
    }

    fn leave_orphans(name: &str) -> (SqliteStore, PathBuf) {
        let store = SqliteStore::open(&temp_dir(name)).unwrap();
        let dir = logs_dir(&store);
        put_days(&dir, &[10]);
        put(&dir, "1970-01-01.sqlite-wal");
        put(&dir, "1970-01-01.sqlite-shm");
        (store, dir)
    }

    #[test]
    fn pass_after_an_interrupted_drop_removes_the_orphans() {
        let (mut store, dir) = leave_orphans("crash_pass");
        assert_eq!(drop_logs(&mut store, 5 * DAY, 10 * DAY), Dropped::Days(1));
        assert_eq!(names(&dir), ["1970-01-11.sqlite"]);
    }

    #[test]
    fn append_after_an_interrupted_drop_ignores_the_orphans() {
        let (mut store, _) = leave_orphans("crash_append");
        let resource = attrs("svc");
        store.append(&[record(20, &resource)]).unwrap();
        assert_eq!(store.scan(0..100).unwrap(), [record(20, &resource)]);
    }

    #[test]
    fn non_regular_sidecar_blocks_creating_the_day() {
        let mut store = SqliteStore::open(&temp_dir("sidecar_dir")).unwrap();
        let dir = logs_dir(&store);
        fs::create_dir(dir.join("1970-01-01.sqlite-wal")).unwrap();
        let resource = attrs("svc");
        assert!(store.append(&[record(10, &resource)]).is_err());
        assert!(!dir.join("1970-01-01.sqlite").exists());
    }

    fn signal_dir(store: &SqliteStore, signal: Signal) -> PathBuf {
        let dir = store.root.join(signal.as_str());
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn oldest_day_across_signals_goes_first() {
        let mut store = SqliteStore::open(&temp_dir("oldest_first")).unwrap();
        let logs = signal_dir(&store, Signal::Logs);
        let metrics = signal_dir(&store, Signal::Metrics);
        put_days(&logs, &[3, 10]);
        put_days(&metrics, &[2, 10]);
        assert_eq!(store.drop_oldest(10 * DAY).unwrap(), Some(2));
        assert_eq!(mains(&metrics), [10]);
        assert_eq!(mains(&logs), [3, 10]);
        assert_eq!(store.drop_oldest(10 * DAY).unwrap(), Some(3));
        assert_eq!(mains(&logs), [10]);
    }

    #[test]
    fn same_day_is_removed_from_every_signal() {
        let mut store = SqliteStore::open(&temp_dir("oldest_all")).unwrap();
        let logs = signal_dir(&store, Signal::Logs);
        let metrics = signal_dir(&store, Signal::Metrics);
        let traces = signal_dir(&store, Signal::Traces);
        for dir in [&logs, &metrics] {
            put_days(dir, &[2, 5]);
        }
        put_days(&traces, &[5, 10]);
        assert_eq!(store.drop_oldest(10 * DAY).unwrap(), Some(2));
        assert_eq!(mains(&logs), [5]);
        assert_eq!(mains(&metrics), [5]);
        assert_eq!(mains(&traces), [5, 10]);
        assert_eq!(store.drop_oldest(10 * DAY).unwrap(), Some(5));
        assert_eq!(mains(&logs), []);
        assert_eq!(mains(&metrics), []);
        assert_eq!(mains(&traces), [10]);
    }

    #[test]
    fn today_and_later_days_are_never_dropped() {
        let mut store = SqliteStore::open(&temp_dir("oldest_today")).unwrap();
        let logs = signal_dir(&store, Signal::Logs);
        let metrics = signal_dir(&store, Signal::Metrics);
        put_days(&logs, &[10, 11]);
        put_days(&metrics, &[10]);
        assert_eq!(store.drop_oldest(10 * DAY + 5).unwrap(), None);
        assert_eq!(mains(&logs), [10, 11]);
        assert_eq!(mains(&metrics), [10]);
    }

    #[test]
    fn missing_signal_dirs_are_skipped() {
        let mut store = SqliteStore::open(&temp_dir("oldest_missing")).unwrap();
        assert_eq!(store.drop_oldest(10 * DAY).unwrap(), None);
    }

    #[test]
    fn foreign_entries_of_an_old_day_stay() {
        let mut store = SqliteStore::open(&temp_dir("oldest_foreign")).unwrap();
        let dir = logs_dir(&store);
        put_days(&dir, &[0, 10]);
        put(&dir, "1970-01-01.sqlite.bak");
        put(&dir, "1970-01-01.txt");
        put(&dir, "1970-1-01.sqlite");
        put(&dir, "x1970-01-01.sqlite");
        put(&dir, "target.bin");
        fs::create_dir(dir.join("1970-01-01.sqlite-wal")).unwrap();
        std::os::unix::fs::symlink(dir.join("target.bin"), dir.join("1970-01-01.sqlite-shm"))
            .unwrap();
        assert_eq!(store.drop_oldest(10 * DAY).unwrap(), Some(0));
        assert_eq!(
            names(&dir),
            [
                "1970-01-01.sqlite-shm",
                "1970-01-01.sqlite-wal",
                "1970-01-01.sqlite.bak",
                "1970-01-01.txt",
                "1970-01-11.sqlite",
                "1970-1-01.sqlite",
                "target.bin",
                "x1970-01-01.sqlite",
            ]
        );
    }

    #[test]
    fn orphan_sidecars_of_an_old_day_are_removed() {
        let mut store = SqliteStore::open(&temp_dir("oldest_orphans")).unwrap();
        let dir = logs_dir(&store);
        put_days(&dir, &[10]);
        put(&dir, "1970-01-01.sqlite-wal");
        put(&dir, "1970-01-01.sqlite-shm");
        assert_eq!(store.drop_oldest(10 * DAY).unwrap(), Some(0));
        assert_eq!(names(&dir), ["1970-01-11.sqlite"]);
    }

    #[test]
    fn append_for_today_works_after_drop_oldest() {
        let mut store = SqliteStore::open(&temp_dir("oldest_append")).unwrap();
        let resource = attrs("svc");
        let old = record(2 * DAY, &resource);
        let today = record(10 * DAY + 1, &resource);
        store.append(&[old]).unwrap();
        assert_eq!(store.drop_oldest(10 * DAY + 2).unwrap(), Some(2));
        store.append(std::slice::from_ref(&today)).unwrap();
        assert_eq!(store.drop_oldest(10 * DAY + 2).unwrap(), None);
        assert_eq!(store.scan(0..11 * DAY).unwrap(), [today]);
    }

    #[test]
    fn counters_become_df_style_usage() {
        let usage = usage_from_counters(100, 40, 30, 4096).unwrap();
        assert_eq!(usage.used_bytes, 60 * 4096);
        assert_eq!(usage.available_bytes, 30 * 4096);
    }

    #[test]
    fn impossible_counters_are_errors() {
        assert!(usage_from_counters(100, 40, 30, 0).is_err());
        assert!(usage_from_counters(0, 0, 0, 4096).is_err());
        assert!(usage_from_counters(100, 101, 0, 4096).is_err());
    }

    #[test]
    fn available_above_free_is_tolerated() {
        let usage = usage_from_counters(100, 40, 50, 1).unwrap();
        assert_eq!(usage.available_bytes, 50);
    }

    #[test]
    fn large_counters_do_not_overflow_or_they_error() {
        let usage = usage_from_counters(u64::MAX / 4096, 0, 0, 4096).unwrap();
        assert!(usage.used_bytes > 0);
        assert!(usage_from_counters(u64::MAX, 0, 0, 2).is_err());
    }

    #[test]
    fn real_directory_reports_usage() {
        let dir = temp_dir("statvfs");
        fs::create_dir_all(&dir).unwrap();
        let usage = statvfs_usage(&dir).unwrap();
        assert!(usage.used_bytes + usage.available_bytes > 0);
    }

    #[test]
    fn missing_directory_is_an_error() {
        let missing = temp_dir("statvfs_missing").join("nope");
        assert!(statvfs_usage(&missing).is_err());
    }

    fn drop_through_port(
        store: &SqliteLogStore,
        cutoff: u64,
        now: u64,
    ) -> Result<(), telemetry::Error> {
        block_on(telemetry::PartitionStore::drop_partitions_before(
            store,
            Signal::Logs,
            cutoff,
            now,
        ))
    }

    fn scan_days(store: &SqliteLogStore, end: u64) -> Result<Page, QueryError> {
        block_on(telemetry::LogStore::scan(store, query(0, end), 1000, None))
    }

    #[test]
    fn port_drops_old_days_and_keeps_recent_ones() {
        let store = SqliteLogStore::start(&temp_dir("port_drop")).unwrap();
        let resource = attrs("svc");
        let records = vec![record(10, &resource), record(10 * DAY + 1, &resource)];
        block_on(telemetry::LogStore::append(&store, records)).unwrap();

        drop_through_port(&store, 5 * DAY, 10 * DAY + 2).unwrap();

        let page = scan_days(&store, 11 * DAY).unwrap();
        let times: Vec<_> = page.records.iter().map(|r| r.time_unix_nano).collect();
        assert_eq!(times, [10 * DAY + 1]);
    }

    #[test]
    fn dead_writer_cannot_drop() {
        let (jobs, queue) = mpsc::channel(1);
        drop(queue);
        let (reads, _) = mpsc::channel(1);
        let store = SqliteLogStore {
            jobs,
            reads,
            data_dir: Arc::from(Path::new(".")),
        };
        assert!(matches!(
            drop_through_port(&store, 5 * DAY, 10 * DAY),
            Err(telemetry::Error::StorageUnavailable)
        ));
    }

    #[test]
    fn port_drops_the_oldest_day_but_never_today() {
        let store = SqliteLogStore::start(&temp_dir("port_oldest")).unwrap();
        let resource = attrs("svc");
        let now = 10 * DAY + 2;
        let records = vec![record(10, &resource), record(10 * DAY + 1, &resource)];
        block_on(telemetry::LogStore::append(&store, records)).unwrap();

        assert!(block_on(telemetry::PartitionStore::drop_oldest_day(&store, now)).unwrap());
        assert!(!block_on(telemetry::PartitionStore::drop_oldest_day(&store, now)).unwrap());

        let page = scan_days(&store, 11 * DAY).unwrap();
        let times: Vec<_> = page.records.iter().map(|r| r.time_unix_nano).collect();
        assert_eq!(times, [10 * DAY + 1]);
    }

    #[test]
    fn dead_writer_cannot_drop_the_oldest_day() {
        let (jobs, queue) = mpsc::channel(1);
        drop(queue);
        let (reads, _) = mpsc::channel(1);
        let store = SqliteLogStore {
            jobs,
            reads,
            data_dir: Arc::from(Path::new(".")),
        };
        assert!(matches!(
            block_on(telemetry::PartitionStore::drop_oldest_day(&store, 10 * DAY)),
            Err(telemetry::Error::StorageUnavailable)
        ));
    }

    #[test]
    fn refused_pass_resolves_ok_and_deletes_nothing() {
        let store = SqliteLogStore::start(&temp_dir("port_refused")).unwrap();
        let resource = attrs("svc");
        block_on(telemetry::LogStore::append(
            &store,
            vec![record(10, &resource)],
        ))
        .unwrap();

        drop_through_port(&store, 100 * DAY, 200 * DAY).unwrap();

        assert_eq!(scan_days(&store, DAY).unwrap().records.len(), 1);
    }

    #[test]
    fn searches_never_see_half_a_dropped_day() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let store = SqliteLogStore::start(&temp_dir("drop_stress")).unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let end = now + DAY;
        let resource = attrs("svc");
        block_on(telemetry::LogStore::append(
            &store,
            vec![record(now, &resource)],
        ))
        .unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let searcher = {
            let (store, stop) = (store.clone(), Arc::clone(&stop));
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let page = scan_days(&store, end).unwrap();
                    let old = page
                        .records
                        .iter()
                        .filter(|r| r.time_unix_nano < DAY)
                        .count();
                    assert!(old == 0 || old == 2, "saw {old} records of the old day");
                    assert!(page.records.len() > old, "today record missing");
                }
            })
        };
        for _ in 0..50 {
            let batch = vec![
                record(10, &resource),
                record(20, &resource),
                record(now, &resource),
            ];
            block_on(telemetry::LogStore::append(&store, batch)).unwrap();
            drop_through_port(&store, DAY, now).unwrap();
        }
        stop.store(true, Ordering::Relaxed);
        searcher.join().unwrap();
    }

    fn metric(name: &str, time: u64, resource: &Arc<[KeyValue]>, value: PointValue) -> Point {
        Point {
            name: name.into(),
            unit: "1".into(),
            resource_attributes: Arc::clone(resource),
            attributes: vec![kv("a", Some(AnyValue::Int(1)))],
            start_time_unix_nano: time.saturating_sub(1),
            time_unix_nano: time,
            flags: 0,
            value,
        }
    }

    fn gauge(name: &str, time: u64, resource: &Arc<[KeyValue]>) -> Point {
        metric(name, time, resource, PointValue::Gauge(Number::Int(3)))
    }

    fn write_points(store: &SqliteLogStore, points: Vec<Point>) {
        block_on(telemetry::MetricStore::append(store, points)).unwrap();
    }

    fn read_points(dir: &Path, end: u64) -> Vec<Point> {
        SqliteStore::open(dir)
            .unwrap()
            .scan_metrics(0..end)
            .unwrap()
    }

    fn metrics_count(dir: &Path, day: &str, table: &str) -> i64 {
        let path = dir.join("metrics").join(format!("{day}.sqlite"));
        Connection::open(path)
            .unwrap()
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap()
    }

    fn round_trip(name: &str, value: PointValue) {
        let dir = temp_dir(name);
        let store = SqliteLogStore::start(&dir).unwrap();
        let point = metric("m", 10, &attrs("svc"), value);
        write_points(&store, vec![point.clone()]);
        assert_eq!(read_points(&dir, 100), [point]);
    }

    #[test]
    fn gauges_round_trip() {
        round_trip("metric_gauge_int", PointValue::Gauge(Number::Int(-7)));
        round_trip(
            "metric_gauge_double",
            PointValue::Gauge(Number::Double(1.5)),
        );
    }

    #[test]
    fn sums_round_trip() {
        let sum = |monotonic, temporality| PointValue::Sum {
            value: Number::Double(2.5),
            monotonic,
            temporality,
        };
        round_trip("metric_sum_cumulative", sum(true, Temporality::Cumulative));
        round_trip("metric_sum_delta", sum(false, Temporality::Delta));
    }

    #[test]
    fn histograms_round_trip() {
        let histogram = |sum, min, max| PointValue::Histogram {
            histogram: telemetry::Histogram {
                count: 3,
                sum,
                min,
                max,
                bucket_counts: vec![1, 2, 0],
                explicit_bounds: vec![0.5, 1.5],
            },
            temporality: Temporality::Delta,
        };
        round_trip(
            "metric_hist_some",
            histogram(Some(4.5), Some(0.1), Some(2.0)),
        );
        round_trip("metric_hist_none", histogram(None, None, None));
    }

    #[test]
    fn nan_gauge_round_trips() {
        let dir = temp_dir("metric_nan");
        let store = SqliteLogStore::start(&dir).unwrap();
        let value = PointValue::Gauge(Number::Double(f64::NAN));
        write_points(&store, vec![metric("m", 10, &attrs("svc"), value)]);
        let points = read_points(&dir, 100);
        assert!(matches!(
            points[0].value,
            PointValue::Gauge(Number::Double(v)) if v.is_nan()
        ));
    }

    #[test]
    fn same_metric_from_two_resources_is_two_series() {
        let dir = temp_dir("metric_resources");
        let store = SqliteLogStore::start(&dir).unwrap();
        let points = vec![gauge("m", 10, &attrs("a")), gauge("m", 11, &attrs("b"))];
        write_points(&store, points);
        assert_eq!(metrics_count(&dir, "1970-01-01", "series"), 2);
    }

    #[test]
    fn same_series_twice_is_one_series_with_two_points() {
        let dir = temp_dir("metric_dedupe");
        let store = SqliteLogStore::start(&dir).unwrap();
        let resource = attrs("svc");
        write_points(&store, vec![gauge("m", 10, &resource)]);
        write_points(&store, vec![gauge("m", 11, &resource)]);
        assert_eq!(metrics_count(&dir, "1970-01-01", "series"), 1);
        assert_eq!(metrics_count(&dir, "1970-01-01", "points"), 2);
    }

    #[test]
    fn different_kind_is_a_different_series() {
        let dir = temp_dir("metric_kind");
        let store = SqliteLogStore::start(&dir).unwrap();
        let resource = attrs("svc");
        let sum = PointValue::Sum {
            value: Number::Int(3),
            monotonic: true,
            temporality: Temporality::Cumulative,
        };
        let points = vec![gauge("m", 10, &resource), metric("m", 11, &resource, sum)];
        write_points(&store, points);
        assert_eq!(metrics_count(&dir, "1970-01-01", "series"), 2);
    }

    #[test]
    fn attribute_order_does_not_split_a_series() {
        let dir = temp_dir("metric_attr_order");
        let store = SqliteLogStore::start(&dir).unwrap();
        let resource = attrs("svc");
        let mut first = gauge("m", 10, &resource);
        first.attributes = vec![kv("a", None), kv("b", None)];
        let mut second = gauge("m", 11, &resource);
        second.attributes = vec![kv("b", None), kv("a", None)];
        write_points(&store, vec![first, second]);
        assert_eq!(metrics_count(&dir, "1970-01-01", "series"), 1);
    }

    #[test]
    fn batch_across_midnight_writes_a_series_in_each_day() {
        let dir = temp_dir("metric_midnight");
        let store = SqliteLogStore::start(&dir).unwrap();
        let resource = attrs("svc");
        write_points(
            &store,
            vec![gauge("m", DAY - 1, &resource), gauge("m", DAY, &resource)],
        );
        assert_eq!(metrics_count(&dir, "1970-01-01", "series"), 1);
        assert_eq!(metrics_count(&dir, "1970-01-02", "series"), 1);
        assert_eq!(read_points(&dir, 2 * DAY).len(), 2);
    }

    #[test]
    fn series_id_is_pinned() {
        let point = gauge("m", 10, &attrs("svc"));
        let id = series_id(
            &point,
            &encode_sorted(&point.resource_attributes),
            &encode_sorted(&point.attributes),
        );
        assert_eq!(id, -4_574_896_864_088_027_000);
    }

    #[test]
    fn port_drops_old_metric_days_and_keeps_today() {
        let dir = temp_dir("metric_port_drop");
        let store = SqliteLogStore::start(&dir).unwrap();
        let resource = attrs("svc");
        let points = vec![
            gauge("m", 10, &resource),
            gauge("m", 10 * DAY + 1, &resource),
        ];
        write_points(&store, points);
        block_on(telemetry::PartitionStore::drop_partitions_before(
            &store,
            Signal::Metrics,
            5 * DAY,
            10 * DAY + 2,
        ))
        .unwrap();
        assert_eq!(mains(&dir.join("metrics")), [10]);
    }

    #[test]
    fn port_drops_the_oldest_metric_day() {
        let dir = temp_dir("metric_port_oldest");
        let store = SqliteLogStore::start(&dir).unwrap();
        let resource = attrs("svc");
        let points = vec![
            gauge("m", 10, &resource),
            gauge("m", 10 * DAY + 1, &resource),
        ];
        write_points(&store, points);
        let now = 10 * DAY + 2;
        assert!(block_on(telemetry::PartitionStore::drop_oldest_day(&store, now)).unwrap());
        assert_eq!(mains(&dir.join("metrics")), [10]);
    }

    #[test]
    fn dead_writer_cannot_append_metrics() {
        let (jobs, queue) = mpsc::channel(1);
        drop(queue);
        let (reads, _) = mpsc::channel(1);
        let store = SqliteLogStore {
            jobs,
            reads,
            data_dir: Arc::from(Path::new(".")),
        };
        let points = vec![gauge("m", 1, &attrs("svc"))];
        assert!(matches!(
            block_on(telemetry::MetricStore::append(&store, points)),
            Err(telemetry::Error::StorageUnavailable)
        ));
    }

    #[test]
    fn logs_and_metrics_on_the_same_day_do_not_collide() {
        let dir = temp_dir("metric_and_logs");
        let store = SqliteLogStore::start(&dir).unwrap();
        let resource = attrs("svc");
        block_on(telemetry::LogStore::append(
            &store,
            vec![record(10, &resource)],
        ))
        .unwrap();
        write_points(&store, vec![gauge("m", 10, &resource)]);
        let reader = SqliteStore::open(&dir).unwrap();
        assert_eq!(reader.scan(0..100).unwrap(), [record(10, &resource)]);
        assert_eq!(
            reader.scan_metrics(0..100).unwrap(),
            [gauge("m", 10, &resource)]
        );
    }

    #[test]
    fn metric_scan_end_is_exclusive_up_to_i64_max() {
        let dir = temp_dir("metric_scan_bounds");
        let store = SqliteLogStore::start(&dir).unwrap();
        let resource = attrs("svc");
        let max = i64::MAX as u64;
        write_points(
            &store,
            vec![gauge("m", 10, &resource), gauge("m", max, &resource)],
        );
        let reader = SqliteStore::open(&dir).unwrap();
        assert_eq!(reader.scan_metrics(0..max + 1).unwrap().len(), 2);
        assert!(reader.scan_metrics(0..10).unwrap().is_empty());
        assert_eq!(reader.scan_metrics(0..11).unwrap().len(), 1);
    }

    fn span(trace: u8, start: u64, resource: &Arc<[KeyValue]>) -> Span {
        Span {
            trace_id: vec![trace; 16],
            span_id: vec![2; 8],
            parent_span_id: vec![3; 8],
            trace_state: "k=v".into(),
            flags: 257,
            name: format!("span {start}"),
            kind: 2,
            start_time_unix_nano: start,
            end_time_unix_nano: start + 5,
            attributes: vec![kv("a", Some(AnyValue::Int(1)))],
            events: Vec::new(),
            links: Vec::new(),
            status_code: 2,
            status_message: "boom".into(),
            resource_attributes: Arc::clone(resource),
            scope_name: "scope".into(),
            scope_version: "1.0".into(),
        }
    }

    fn write_spans(store: &SqliteLogStore, spans: Vec<Span>) {
        block_on(telemetry::TraceStore::append(store, spans)).unwrap();
    }

    #[test]
    fn spans_round_trip() {
        let dir = temp_dir("span_round_trip");
        let store = SqliteLogStore::start(&dir).unwrap();
        let resource = attrs("svc");
        let mut full = span(1, 10, &resource);
        full.events = vec![
            SpanEvent {
                time_unix_nano: 11,
                name: "e1".into(),
                attributes: vec![kv("ea", Some(AnyValue::String("x".into())))],
            },
            SpanEvent {
                time_unix_nano: 12,
                name: "e2".into(),
                attributes: Vec::new(),
            },
        ];
        full.links = vec![SpanLink {
            trace_id: vec![9; 16],
            span_id: vec![8; 8],
            trace_state: "l=1".into(),
            attributes: vec![kv("la", Some(AnyValue::Bool(true)))],
            flags: 513,
        }];
        let bare = Span {
            trace_state: String::new(),
            flags: 0,
            status_code: 0,
            status_message: String::new(),
            attributes: Vec::new(),
            ..span(1, 20, &resource)
        };
        write_spans(&store, vec![full.clone(), bare.clone()]);
        let reader = SqliteStore::open(&dir).unwrap();
        assert_eq!(reader.scan_trace(&[1; 16]).unwrap(), [full, bare]);
    }

    #[test]
    fn trace_across_midnight_is_read_back_whole() {
        let dir = temp_dir("span_midnight");
        let store = SqliteLogStore::start(&dir).unwrap();
        let resource = attrs("svc");
        let spans = vec![span(1, DAY, &resource), span(1, DAY - 1, &resource)];
        write_spans(&store, spans);
        assert_eq!(mains(&dir.join("traces")), [0, 1]);
        let reader = SqliteStore::open(&dir).unwrap();
        let times: Vec<_> = reader
            .scan_trace(&[1; 16])
            .unwrap()
            .iter()
            .map(|s| s.start_time_unix_nano)
            .collect();
        assert_eq!(times, [DAY - 1, DAY]);
    }

    #[test]
    fn scan_trace_returns_only_that_trace() {
        let dir = temp_dir("span_one_trace");
        let store = SqliteLogStore::start(&dir).unwrap();
        let resource = attrs("svc");
        write_spans(&store, vec![span(1, 10, &resource), span(2, 11, &resource)]);
        let reader = SqliteStore::open(&dir).unwrap();
        assert_eq!(
            reader.scan_trace(&[2; 16]).unwrap(),
            [span(2, 11, &resource)]
        );
        assert!(reader.scan_trace(&[3; 16]).unwrap().is_empty());
    }

    /// Span `id` of trace 1; parent 0 is a root with an empty parent id.
    fn node(id: u8, parent: u8, start: u64, end: u64, resource: &Arc<[KeyValue]>) -> Span {
        Span {
            span_id: vec![id; 8],
            parent_span_id: if parent == 0 { vec![] } else { vec![parent; 8] },
            name: format!("n{id}"),
            end_time_unix_nano: end,
            status_code: 0,
            ..span(1, start, resource)
        }
    }

    fn trace_of(name: &str, spans: Vec<Span>) -> Option<Trace> {
        let dir = temp_dir(name);
        write_spans(&SqliteLogStore::start(&dir).unwrap(), spans);
        SqliteStore::open(&dir)
            .unwrap()
            .trace(&[1; 16], || false)
            .unwrap()
    }

    #[test]
    fn trace_summary_is_exact_across_midnight() {
        let resource = attrs("svc");
        let child = Span {
            status_code: 2,
            ..node(2, 1, DAY + 5, DAY + 20, &resource)
        };
        let trace = trace_of(
            "trace_midnight",
            vec![node(1, 0, DAY - 10, DAY - 5, &resource), child],
        );
        let trace = trace.unwrap();
        assert_eq!(trace.spans.len(), 2);
        assert_eq!(trace.spans[0].name, "n1");
        assert_eq!(
            trace.summary,
            TraceSummary {
                trace_id: vec![1; 16],
                start_unix_nano: DAY - 10,
                duration_nanos: 30,
                span_count: 2,
                error: true,
                root: Some(TraceRoot {
                    service: Some("svc".into()),
                    name: "n1".into(),
                }),
                incomplete: false,
            }
        );
        assert!(!trace.truncated());
    }

    #[test]
    fn child_only_trace_has_no_root_and_is_incomplete() {
        let trace = trace_of("trace_child_only", vec![node(2, 1, 10, 20, &attrs("svc"))]);
        let summary = trace.unwrap().summary;
        assert_eq!(summary.root, None);
        assert!(summary.incomplete);
    }

    #[test]
    fn all_zero_parent_is_a_root() {
        let span = Span {
            parent_span_id: vec![0; 8],
            ..node(1, 0, 10, 20, &attrs("svc"))
        };
        let trace = trace_of("trace_zero_parent", vec![span]);
        let summary = trace.unwrap().summary;
        assert_eq!(summary.root.map(|root| root.name), Some("n1".into()));
        assert!(!summary.incomplete);
    }

    #[test]
    fn earliest_root_wins() {
        let resource = attrs("svc");
        let trace = trace_of(
            "trace_two_roots",
            vec![
                node(2, 0, DAY + 1, DAY + 2, &resource),
                node(1, 0, 5, 6, &resource),
            ],
        );
        assert_eq!(
            trace.unwrap().summary.root.map(|root| root.name),
            Some("n1".into())
        );
    }

    #[test]
    fn root_without_service_name_has_no_service() {
        let trace = trace_of(
            "trace_no_service",
            vec![node(1, 0, 10, 20, &Arc::from(Vec::new()))],
        );
        assert_eq!(trace.unwrap().summary.root.unwrap().service, None);
    }

    #[test]
    fn root_with_a_missing_parent_is_incomplete() {
        let resource = attrs("svc");
        let trace = trace_of(
            "trace_orphan",
            vec![node(1, 0, 10, 20, &resource), node(2, 9, 11, 12, &resource)],
        );
        let summary = trace.unwrap().summary;
        assert!(summary.root.is_some());
        assert!(summary.incomplete);
    }

    #[test]
    fn lowered_caps_truncate_but_keep_the_full_count() {
        let resource = attrs("svc");
        let dir = temp_dir("trace_caps");
        let spans = (1..=3).map(|n| node(n, 0, u64::from(n), 20, &resource));
        write_spans(&SqliteLogStore::start(&dir).unwrap(), spans.collect());
        let reader = SqliteStore::open(&dir).unwrap();
        for (max_spans, max_bytes) in [(2, usize::MAX), (usize::MAX, 0)] {
            let trace = reader
                .trace_capped(&[1; 16], max_spans, max_bytes, || false)
                .unwrap()
                .unwrap();
            assert_eq!(trace.summary.span_count, 3);
            assert!(trace.truncated());
            assert!(trace.incomplete());
            assert!(!trace.summary.incomplete);
            assert!(!trace.spans.is_empty() && trace.spans.len() < 3);
            assert_eq!(trace.spans[0].name, "n1");
        }
    }

    #[test]
    fn unknown_trace_is_none() {
        let dir = temp_dir("trace_unknown");
        write_spans(
            &SqliteLogStore::start(&dir).unwrap(),
            vec![node(1, 0, 10, 20, &attrs("svc"))],
        );
        let reader = SqliteStore::open(&dir).unwrap();
        assert_eq!(reader.trace(&[9; 16], || false).unwrap(), None);
    }

    #[test]
    fn cancelled_trace_read_returns_none() {
        let dir = temp_dir("trace_cancelled");
        write_spans(
            &SqliteLogStore::start(&dir).unwrap(),
            vec![node(1, 0, 10, 20, &attrs("svc"))],
        );
        let reader = SqliteStore::open(&dir).unwrap();
        assert_eq!(reader.trace(&[1; 16], || true).unwrap(), None);
    }

    #[test]
    fn trace_read_creates_no_files() {
        let dir = temp_dir("trace_no_files");
        write_spans(
            &SqliteLogStore::start(&dir).unwrap(),
            vec![node(1, 0, 10, 20, &attrs("svc"))],
        );
        let traces = dir.join("traces");
        let before = names(&traces);
        let reader = SqliteStore::open(&dir).unwrap();
        assert!(reader.trace(&[1; 16], || false).unwrap().is_some());
        assert_eq!(names(&traces), before);
    }

    #[test]
    fn statement_past_the_deadline_is_interrupted() {
        let resource = attrs("svc");
        let dir = temp_dir("trace_deadline");
        let spans = (0..2000).map(|n| node(1, 0, n, n + 1, &resource));
        write_spans(&SqliteLogStore::start(&dir).unwrap(), spans.collect());
        let path = dir.join("traces").join(format!("{}.sqlite", day_name(0)));
        let sql = "SELECT count(*) FROM spans WHERE name LIKE '%zzz%'";

        let late = open_read_only(&path, &Deadline::new(Duration::ZERO)).unwrap();
        let err = late.query_row(sql, [], |row| row.get::<_, i64>(0));
        assert!(matches!(
            err,
            Err(rusqlite::Error::SqliteFailure(failure, _))
                if failure.code == rusqlite::ErrorCode::OperationInterrupted
        ));

        let ok = open_read_only(&path, &Deadline::new(Duration::from_secs(60))).unwrap();
        assert_eq!(
            ok.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap(),
            0
        );
    }

    #[test]
    fn an_interrupted_metric_read_times_out_and_the_reader_survives() {
        let dir = temp_dir("metric_reader_timeout");
        let store = SqliteLogStore::start_with(&dir, Duration::ZERO).unwrap();
        let points = (0..3000).map(|n| sum_point("m", 10 + n, 1, true, 0));
        write_points(&store, points.collect());
        let query = metric_query(0, DAY, DAY, telemetry::Aggregation::Sum);
        let err = block_on(telemetry::MetricStore::aggregate(&store, query)).unwrap_err();
        assert!(matches!(err, QueryError::TimedOut));
        let empty = block_on(telemetry::MetricStore::names(&store, 5 * DAY, 6 * DAY, 10));
        assert!(empty.unwrap().is_empty());
    }

    fn tspan(
        trace: u8,
        id: u8,
        start: u64,
        end: u64,
        status: i32,
        resource: &Arc<[KeyValue]>,
    ) -> Span {
        Span {
            trace_id: vec![trace; 16],
            span_id: vec![id; 8],
            parent_span_id: Vec::new(),
            name: "op".into(),
            end_time_unix_nano: end,
            status_code: status,
            ..span(trace, start, resource)
        }
    }

    fn tquery(start: u64, end: u64) -> TraceQuery {
        TraceQuery {
            start_unix_nano: start,
            end_unix_nano: end,
            service: None,
            operation: None,
            min_duration_nanos: None,
            errors_only: false,
        }
    }

    fn trace_store(name: &str, spans: Vec<Span>) -> (PathBuf, SqliteStore) {
        let dir = temp_dir(name);
        write_spans(&SqliteLogStore::start(&dir).unwrap(), spans);
        let reader = SqliteStore::open(&dir).unwrap();
        (dir, reader)
    }

    const WIDE: Budget = Budget {
        rows: usize::MAX,
        examined_bytes: usize::MAX,
        kept_bytes: usize::MAX,
    };

    fn trace_pages(
        store: &SqliteStore,
        query: &TraceQuery,
        limit: usize,
        budget: Budget,
    ) -> Vec<TracePage> {
        let mut out = Vec::new();
        let mut after = None;
        loop {
            let page = store
                .search_traces(query, limit, after, budget, || false)
                .unwrap();
            after = page.next;
            out.push(page);
            if after.is_none() {
                return out;
            }
            assert!(out.len() < 100, "paging did not end");
        }
    }

    fn trace_ids(pages: &[TracePage]) -> Vec<u8> {
        pages
            .iter()
            .flat_map(|page| &page.traces)
            .map(|summary| summary.trace_id[0])
            .collect()
    }

    #[test]
    fn traces_come_newest_first_whatever_the_insert_order() {
        let r = attrs("svc");
        let (_, store) = trace_store(
            "ts_order",
            vec![
                tspan(1, 1, 30, 31, 0, &r),
                tspan(2, 1, 10, 11, 0, &r),
                tspan(3, 1, 20, 21, 0, &r),
            ],
        );
        let pages = trace_pages(&store, &tquery(0, 100), 10, WIDE);
        assert_eq!(trace_ids(&pages), [1, 3, 2]);
    }

    #[test]
    fn equal_rowids_across_days_page_without_gap_or_duplicate() {
        let r = attrs("svc");
        let (_, store) = trace_store(
            "ts_rowids",
            vec![
                tspan(1, 1, 10, 11, 0, &r),
                tspan(2, 1, DAY + 10, DAY + 11, 0, &r),
            ],
        );
        let pages = trace_pages(&store, &tquery(0, 2 * DAY), 1, WIDE);
        assert_eq!(trace_ids(&pages), [2, 1]);
    }

    #[test]
    fn a_trace_with_several_matching_spans_appears_once_at_its_newest() {
        let r = attrs("svc");
        let (_, store) = trace_store(
            "ts_once",
            vec![
                tspan(1, 1, 10, 11, 0, &r),
                tspan(1, 2, 20, 21, 0, &r),
                tspan(1, 3, 30, 31, 0, &r),
                tspan(2, 1, 25, 26, 0, &r),
            ],
        );
        let pages = trace_pages(&store, &tquery(0, 100), 1, WIDE);
        assert_eq!(trace_ids(&pages), [1, 2]);
    }

    #[test]
    fn service_and_duration_must_hold_on_the_same_span() {
        let mut slow = tspan(1, 2, 20, 120, 0, &attrs("b"));
        slow.name = "op".into();
        let (_, store) = trace_store(
            "ts_same_span",
            vec![tspan(1, 1, 10, 15, 0, &attrs("a")), slow],
        );
        let query = TraceQuery {
            service: Some("a".into()),
            min_duration_nanos: Some(50),
            ..tquery(0, 100)
        };
        assert!(trace_ids(&trace_pages(&store, &query, 10, WIDE)).is_empty());
        let query = TraceQuery {
            service: Some("b".into()),
            ..query
        };
        assert_eq!(trace_ids(&trace_pages(&store, &query, 10, WIDE)), [1]);
    }

    #[test]
    fn errors_only_accepts_an_error_on_a_span_outside_the_range() {
        let r = attrs("svc");
        let (_, store) = trace_store(
            "ts_error_outside",
            vec![
                tspan(1, 1, 10, 11, 0, &r),
                tspan(1, 2, DAY + 10, DAY + 11, 2, &r),
            ],
        );
        let query = TraceQuery {
            errors_only: true,
            ..tquery(0, DAY)
        };
        let pages = trace_pages(&store, &query, 10, WIDE);
        let summary = &pages[0].traces[0];
        assert!(summary.error);
        assert_eq!(summary.span_count, 2);
    }

    #[test]
    fn errors_only_rejects_a_trace_without_error_on_every_page() {
        let r = attrs("svc");
        let (_, store) = trace_store(
            "ts_error_none",
            vec![
                tspan(1, 1, 30, 31, 0, &r),
                tspan(2, 1, 25, 26, 2, &r),
                tspan(3, 1, 20, 21, 2, &r),
                tspan(1, 2, 10, 11, 0, &r),
            ],
        );
        let query = TraceQuery {
            errors_only: true,
            ..tquery(0, 100)
        };
        assert_eq!(trace_ids(&trace_pages(&store, &query, 1, WIDE)), [2, 3]);
        let plain = tquery(0, 100);
        assert_eq!(trace_ids(&trace_pages(&store, &plain, 1, WIDE)), [1, 2, 3]);
    }

    #[test]
    fn forged_cursors_stay_inside_the_range() {
        let r = attrs("svc");
        let (_, store) = trace_store(
            "ts_forged",
            vec![
                tspan(1, 1, 10, 11, 0, &r),
                tspan(2, 1, 20, 21, 0, &r),
                tspan(3, 1, 30, 31, 0, &r),
            ],
        );
        let page = |query: TraceQuery, time, sequence| {
            let after = Cursor {
                time_unix_nano: time,
                sequence,
            };
            store
                .search_traces(&query, 10, Some(after), WIDE, || false)
                .unwrap()
        };
        let above = page(tquery(0, 25), 1000, 1);
        assert_eq!(trace_ids(&[above]), [2, 1]);
        let below = page(tquery(15, 40), 5, 1);
        assert!(below.traces.is_empty());
        assert_eq!(below.next, None);
        let equal = page(tquery(0, 40), 20, 0);
        assert_eq!(trace_ids(&[equal]), [1]);
    }

    #[test]
    fn a_row_budget_of_one_still_pages_to_the_end() {
        let r = attrs("svc");
        let (_, store) = trace_store(
            "ts_rows",
            vec![
                tspan(1, 1, 10, 11, 0, &r),
                tspan(2, 1, 20, 21, 0, &r),
                tspan(3, 1, 30, 31, 0, &r),
            ],
        );
        let budget = Budget { rows: 1, ..WIDE };
        let pages = trace_pages(&store, &tquery(0, 100), 10, budget);
        assert_eq!(trace_ids(&pages), [3, 2, 1]);
        assert!(pages.len() > 1);
    }

    #[test]
    fn examined_bytes_end_a_page_after_the_candidate_finishes() {
        let r = attrs("svc");
        let (_, store) = trace_store(
            "ts_bytes",
            vec![tspan(1, 1, 10, 11, 0, &r), tspan(2, 1, 20, 21, 0, &r)],
        );
        let budget = Budget {
            examined_bytes: 1,
            ..WIDE
        };
        let pages = trace_pages(&store, &tquery(0, 100), 10, budget);
        assert_eq!(pages[0].traces.len(), 1);
        assert!(pages[0].next.is_some());
        assert_eq!(trace_ids(&pages), [2, 1]);
    }

    #[test]
    fn a_trace_bigger_than_the_row_budget_still_progresses() {
        let r = attrs("svc");
        let mut spans: Vec<_> = (1..=5)
            .map(|n| tspan(1, n, u64::from(n), 50, 0, &r))
            .collect();
        spans.push(tspan(2, 1, 0, 1, 0, &r));
        let (_, store) = trace_store("ts_big", spans);
        let budget = Budget { rows: 2, ..WIDE };
        let pages = trace_pages(&store, &tquery(0, 100), 10, budget);
        assert_eq!(trace_ids(&pages), [1, 2]);
        assert_eq!(pages[0].traces[0].span_count, 5);
    }

    #[test]
    fn cancelling_at_any_point_returns_nothing_or_the_whole_page() {
        let r = attrs("svc");
        let (_, store) = trace_store(
            "ts_cancel",
            vec![
                tspan(1, 1, 10, 11, 0, &r),
                tspan(1, 2, 30, 31, 0, &r),
                tspan(2, 1, 20, 21, 0, &r),
            ],
        );
        let after = Some(Cursor {
            time_unix_nano: 40,
            sequence: 1,
        });
        for after in [None, after] {
            let query = tquery(0, 100);
            let full = store
                .search_traces(&query, 10, after, WIDE, || false)
                .unwrap();
            assert!(!full.traces.is_empty());
            assert!(
                store
                    .search_traces(&query, 10, after, WIDE, || true)
                    .unwrap()
                    .traces
                    .is_empty()
            );
            let mut cut = false;
            for allowed in 0..200 {
                let calls = std::cell::Cell::new(0);
                let page = store
                    .search_traces(&query, 10, after, WIDE, || {
                        calls.set(calls.get() + 1);
                        calls.get() > allowed
                    })
                    .unwrap();
                if page.traces.is_empty() {
                    assert_eq!(page.next, None);
                    cut = true;
                } else {
                    assert_eq!(page, full);
                }
            }
            assert!(cut);
        }
    }

    #[test]
    fn summaries_count_spans_of_days_outside_the_range() {
        let r = attrs("svc");
        let (_, store) = trace_store(
            "ts_outside",
            vec![
                tspan(1, 1, 10, 11, 0, &r),
                tspan(1, 2, DAY + 10, DAY + 11, 0, &r),
            ],
        );
        let pages = trace_pages(&store, &tquery(0, DAY), 10, WIDE);
        assert_eq!(pages[0].traces[0].span_count, 2);
    }

    #[test]
    fn trace_search_creates_no_files() {
        let r = attrs("svc");
        let (dir, store) = trace_store("ts_no_files", vec![tspan(1, 1, 10, 11, 0, &r)]);
        let traces = dir.join("traces");
        let before = names(&traces);
        let pages = trace_pages(&store, &tquery(0, DAY), 10, WIDE);
        assert_eq!(trace_ids(&pages), [1]);
        assert_eq!(names(&traces), before);
    }

    #[test]
    fn interrupted_statement_is_a_timeout() {
        let err = Error::Sqlite(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
            None,
        ));
        assert!(matches!(query_error(err), QueryError::TimedOut));
    }

    #[test]
    fn an_interrupted_trace_read_times_out_and_the_reader_survives() {
        let r = attrs("svc");
        let dir = temp_dir("trace_reader_timeout");
        let store = SqliteLogStore::start_with(&dir, Duration::ZERO).unwrap();
        let big = (0..3000).map(|n| node(1, 0, n, n + 1, &r));
        let small = tspan(2, 1, 10, 11, 0, &r);
        write_spans(&store, big.chain([small]).collect());
        let big_trace = block_on(telemetry::TraceStore::trace(&store, vec![1; 16]));
        assert!(matches!(big_trace, Err(QueryError::TimedOut)));
        let search = block_on(telemetry::TraceStore::search_traces(
            &store,
            tquery(0, 100_000),
            10,
            None,
        ));
        assert!(matches!(search, Err(QueryError::TimedOut)));
        let small_trace = block_on(telemetry::TraceStore::trace(&store, vec![2; 16]));
        assert_eq!(small_trace.unwrap().unwrap().spans.len(), 1);
    }

    #[test]
    fn traces_round_trip_through_the_reader_thread() {
        let r = attrs("svc");
        let dir = temp_dir("trace_reader_thread");
        let store = SqliteLogStore::start(&dir).unwrap();
        write_spans(
            &store,
            vec![tspan(1, 1, 10, 11, 0, &r), tspan(2, 1, 20, 21, 0, &r)],
        );
        let page = block_on(telemetry::TraceStore::search_traces(
            &store,
            tquery(0, 100),
            10,
            None,
        ))
        .unwrap();
        assert_eq!(trace_ids(&[page]), [2, 1]);
        let found = block_on(telemetry::TraceStore::trace(&store, vec![1; 16])).unwrap();
        assert_eq!(found.unwrap().spans.len(), 1);
        let missing = block_on(telemetry::TraceStore::trace(&store, vec![9; 16])).unwrap();
        assert!(missing.is_none());
    }

    #[test]
    fn only_the_trace_id_is_indexed() {
        let dir = temp_dir("span_indexes");
        let store = SqliteLogStore::start(&dir).unwrap();
        write_spans(&store, vec![span(1, 10, &attrs("svc"))]);
        let conn = Connection::open(dir.join("traces").join("1970-01-01.sqlite")).unwrap();
        let mut select = conn
            .prepare(
                "SELECT name FROM sqlite_master
                 WHERE type = 'index' AND tbl_name = 'spans' AND name NOT LIKE 'sqlite_autoindex%'",
            )
            .unwrap();
        let names: Vec<String> = select
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(names, ["spans_trace_id"]);
    }

    #[test]
    fn port_drops_old_trace_days_and_keeps_today() {
        let dir = temp_dir("span_port_drop");
        let store = SqliteLogStore::start(&dir).unwrap();
        let resource = attrs("svc");
        write_spans(
            &store,
            vec![span(1, 10, &resource), span(1, 10 * DAY + 1, &resource)],
        );
        block_on(telemetry::PartitionStore::drop_partitions_before(
            &store,
            Signal::Traces,
            5 * DAY,
            10 * DAY + 2,
        ))
        .unwrap();
        assert_eq!(mains(&dir.join("traces")), [10]);
    }

    #[test]
    fn port_drops_the_oldest_trace_day() {
        let dir = temp_dir("span_port_oldest");
        let store = SqliteLogStore::start(&dir).unwrap();
        let resource = attrs("svc");
        write_spans(
            &store,
            vec![span(1, 10, &resource), span(1, 10 * DAY + 1, &resource)],
        );
        let now = 10 * DAY + 2;
        assert!(block_on(telemetry::PartitionStore::drop_oldest_day(&store, now)).unwrap());
        assert_eq!(mains(&dir.join("traces")), [10]);
    }

    #[test]
    fn dead_writer_cannot_append_traces() {
        let (jobs, queue) = mpsc::channel(1);
        drop(queue);
        let (reads, _) = mpsc::channel(1);
        let store = SqliteLogStore {
            jobs,
            reads,
            data_dir: Arc::from(Path::new(".")),
        };
        let spans = vec![span(1, 1, &attrs("svc"))];
        assert!(matches!(
            block_on(telemetry::TraceStore::append(&store, spans)),
            Err(telemetry::Error::StorageUnavailable)
        ));
    }

    const SEC: u64 = 1_000_000_000;

    fn sum_point(name: &str, time: u64, value: i64, monotonic: bool, flags: u32) -> Point {
        Point {
            start_time_unix_nano: 1,
            flags,
            ..metric(
                name,
                time,
                &attrs("svc"),
                PointValue::Sum {
                    value: Number::Int(value),
                    monotonic,
                    temporality: Temporality::Cumulative,
                },
            )
        }
    }

    fn counter_point(time: u64, value: i64) -> Point {
        sum_point("m", time, value, true, 0)
    }

    fn metric_query(
        start: u64,
        end: u64,
        step: u64,
        aggregation: telemetry::Aggregation,
    ) -> MetricQuery {
        MetricQuery {
            name: "m".into(),
            start_unix_nano: start,
            end_unix_nano: end,
            step_nanos: step,
            attributes: Vec::new(),
            by: Vec::new(),
            aggregation,
        }
    }

    fn aggregate(dir: &Path, query: &MetricQuery, max_rows: usize) -> Result<MetricResult, Error> {
        SqliteStore::open(dir).unwrap().aggregate_metrics(
            query,
            telemetry::DEFAULT_METRIC_LIMITS,
            max_rows,
            || false,
        )
    }

    fn first_values(result: &MetricResult) -> Vec<Option<f64>> {
        result.groups[0].values.clone()
    }

    fn stored(name: &str, points: Vec<Point>) -> PathBuf {
        let dir = temp_dir(name);
        let store = SqliteLogStore::start(&dir).unwrap();
        write_points(&store, points);
        dir
    }

    #[test]
    fn one_series_on_three_days_counts_once() {
        let dir = stored(
            "agg_three_days",
            vec![
                gauge("m", 10, &attrs("svc")),
                gauge("m", DAY + 10, &attrs("svc")),
                gauge("m", 2 * DAY + 10, &attrs("svc")),
            ],
        );
        let limits = MetricLimits {
            series: 1,
            ..telemetry::DEFAULT_METRIC_LIMITS
        };
        let query = metric_query(0, 3 * DAY, DAY, telemetry::Aggregation::Sum);
        let result = SqliteStore::open(&dir)
            .unwrap()
            .aggregate_metrics(&query, limits, 100, || false)
            .unwrap();
        assert_eq!(first_values(&result), vec![Some(3.0); 3]);
    }

    /// Offsets in seconds inside each Step: two points per Step, none in Step 3.
    fn one_step_matches_the_wide_query(
        name: &str,
        aggregation: telemetry::Aggregation,
        point: impl Fn(u64, i64) -> Point,
    ) {
        let (start, step) = (100 * SEC, 10 * SEC);
        let mut points = vec![point(start - 5 * SEC, 1)];
        for k in (0..10u64).filter(|k| *k != 3) {
            for (offset, value) in [(2, 10 + k as i64), (7, 40 + 3 * k as i64)] {
                points.push(point(start + k * step + offset * SEC, value));
            }
        }
        let dir = stored(name, points);
        let wide = metric_query(start, start + 10 * step, step, aggregation);
        let wide = first_values(&aggregate(&dir, &wide, 1000).unwrap());
        // A Step with no point yields no group, which reads as no value.
        let values = |result: &MetricResult| {
            result
                .groups
                .first()
                .map_or(vec![None], |_| first_values(result))
        };
        for k in [0, 1, 3, 5, 9] {
            let one = metric_query(start + k * step, start + (k + 1) * step, step, aggregation);
            let one = values(&aggregate(&dir, &one, 1000).unwrap());
            assert_eq!(one, vec![wide[k as usize]], "{aggregation:?} step {k}");
        }
    }

    #[test]
    fn a_one_step_query_equals_that_step_of_a_wider_query() {
        let gauge_at = |time, value| {
            metric(
                "m",
                time,
                &attrs("svc"),
                PointValue::Gauge(Number::Int(value)),
            )
        };
        for (i, aggregation) in [
            telemetry::Aggregation::Sum,
            telemetry::Aggregation::Avg,
            telemetry::Aggregation::Min,
            telemetry::Aggregation::Max,
            telemetry::Aggregation::Last,
        ]
        .into_iter()
        .enumerate()
        {
            one_step_matches_the_wide_query(&format!("one_step_{i}"), aggregation, gauge_at);
        }
        one_step_matches_the_wide_query(
            "one_step_rate",
            telemetry::Aggregation::Rate,
            |time, value| counter_point(time, value * 100),
        );
        one_step_matches_the_wide_query(
            "one_step_p95",
            telemetry::Aggregation::P95,
            |time, value| {
                let value = value as u64;
                metric(
                    "m",
                    time,
                    &attrs("svc"),
                    PointValue::Histogram {
                        histogram: telemetry::Histogram {
                            count: value + 3,
                            sum: None,
                            min: None,
                            max: None,
                            bucket_counts: vec![value, 2, 1],
                            explicit_bounds: vec![1.0, 5.0],
                        },
                        temporality: Temporality::Delta,
                    },
                )
            },
        );
    }

    #[test]
    fn counter_rate_is_continuous_across_midnight() {
        let points = (0..6)
            .map(|i| counter_point(DAY - 25 * SEC + i * 10 * SEC, i as i64 * 100))
            .collect();
        let dir = stored("agg_midnight", points);
        let query = metric_query(
            DAY - 30 * SEC,
            DAY + 30 * SEC,
            10 * SEC,
            telemetry::Aggregation::Rate,
        );
        let result = aggregate(&dir, &query, 100).unwrap();
        assert_eq!(
            first_values(&result),
            vec![
                None,
                Some(10.0),
                Some(10.0),
                Some(10.0),
                Some(10.0),
                Some(10.0)
            ]
        );
    }

    #[test]
    fn baseline_is_found_in_the_previous_day_file() {
        let dir = stored(
            "agg_baseline_prev",
            vec![
                counter_point(DAY - 5 * SEC, 100),
                counter_point(DAY + 5 * SEC, 150),
                counter_point(DAY + 15 * SEC, 250),
            ],
        );
        let query = metric_query(DAY, DAY + 20 * SEC, 10 * SEC, telemetry::Aggregation::Rate);
        let result = aggregate(&dir, &query, 100).unwrap();
        assert_eq!(first_values(&result), vec![Some(5.0), Some(10.0)]);
    }

    #[test]
    fn baseline_older_than_the_baseline_days_is_not_found() {
        let dir = stored(
            "agg_baseline_old",
            vec![
                counter_point(10 * SEC, 100),
                counter_point(2 * DAY + 5 * SEC, 150),
                counter_point(2 * DAY + 15 * SEC, 250),
            ],
        );
        let query = metric_query(
            2 * DAY,
            2 * DAY + 20 * SEC,
            10 * SEC,
            telemetry::Aggregation::Rate,
        );
        let result = aggregate(&dir, &query, 100).unwrap();
        assert_eq!(first_values(&result), vec![None, Some(10.0)]);
    }

    #[test]
    fn baseline_rows_count_toward_max_rows() {
        let dir = stored(
            "agg_baseline_rows",
            vec![
                counter_point(DAY - 5 * SEC, 100),
                counter_point(DAY + 5 * SEC, 150),
            ],
        );
        let query = metric_query(DAY, DAY + 10 * SEC, 10 * SEC, telemetry::Aggregation::Rate);
        assert!(aggregate(&dir, &query, 1).is_err());
        assert_eq!(
            first_values(&aggregate(&dir, &query, 2).unwrap()),
            vec![Some(5.0)]
        );
    }

    #[test]
    fn ineligible_newest_baseline_row_is_skipped() {
        let dir = stored(
            "agg_baseline_flag",
            vec![
                counter_point(DAY - 9 * SEC, 100),
                sum_point("m", DAY - 5 * SEC, 999, true, 1),
                counter_point(DAY + 5 * SEC, 150),
            ],
        );
        let query = metric_query(DAY, DAY + 10 * SEC, 10 * SEC, telemetry::Aggregation::Rate);
        let result = aggregate(&dir, &query, 3).unwrap();
        assert_eq!(first_values(&result), vec![Some(5.0)]);
    }

    #[test]
    fn name_and_attribute_filters_apply() {
        let dir = stored(
            "agg_filters",
            vec![
                gauge("m", 10, &attrs("a")),
                gauge("m", 11, &attrs("b")),
                gauge("other", 12, &attrs("a")),
            ],
        );
        let mut query = metric_query(0, 100, 100, telemetry::Aggregation::Sum);
        assert_eq!(
            first_values(&aggregate(&dir, &query, 100).unwrap()),
            vec![Some(6.0)]
        );
        query.attributes = vec![("service.name".into(), AnyValue::String("a".into()))];
        assert_eq!(
            first_values(&aggregate(&dir, &query, 100).unwrap()),
            vec![Some(3.0)]
        );
        query.name = "missing".into();
        assert!(aggregate(&dir, &query, 100).unwrap().groups.is_empty());
    }

    #[test]
    fn histogram_series_on_a_later_day_fails_a_sum_query() {
        let histogram = Point {
            resource_attributes: attrs("other"),
            ..metric(
                "m",
                DAY + 10,
                &attrs("other"),
                PointValue::Histogram {
                    histogram: telemetry::Histogram {
                        count: 1,
                        sum: None,
                        min: None,
                        max: None,
                        bucket_counts: vec![1, 0],
                        explicit_bounds: vec![1.0],
                    },
                    temporality: Temporality::Delta,
                },
            )
        };
        let dir = stored(
            "agg_hist_sum",
            vec![gauge("m", 10, &attrs("svc")), histogram],
        );
        let query = metric_query(0, 2 * DAY, DAY, telemetry::Aggregation::Sum);
        let err = aggregate(&dir, &query, 100).unwrap_err();
        assert!(matches!(err, Error::Query(QueryError::InvalidQuery(_))));
    }

    #[test]
    fn too_many_rows_fail() {
        let dir = stored(
            "agg_rows",
            (1..=3).map(|t| gauge("m", t, &attrs("svc"))).collect(),
        );
        let query = metric_query(0, 100, 100, telemetry::Aggregation::Sum);
        let err = aggregate(&dir, &query, 2).unwrap_err();
        assert!(err.to_string().contains("too many points"));
        assert!(aggregate(&dir, &query, 3).is_ok());
    }

    #[test]
    fn cancelled_aggregation_returns_no_groups() {
        let dir = stored(
            "agg_cancel",
            (1..=20).map(|t| gauge("m", t, &attrs("svc"))).collect(),
        );
        let query = metric_query(0, 100, 100, telemetry::Aggregation::Sum);
        let calls = std::cell::Cell::new(0);
        let result = SqliteStore::open(&dir)
            .unwrap()
            .aggregate_metrics(&query, telemetry::DEFAULT_METRIC_LIMITS, 100, || {
                calls.set(calls.get() + 1);
                calls.get() >= 5
            })
            .unwrap();
        assert!(result.groups.is_empty());
        assert_eq!(result.timestamps_unix_nano, vec![0]);
        assert!(calls.get() < 20);
    }

    #[test]
    fn metric_names_are_distinct_sorted_and_capped() {
        let dir = stored(
            "agg_names",
            vec![
                gauge("b", 10, &attrs("svc")),
                gauge("a", 11, &attrs("svc")),
                gauge("c", DAY + 10, &attrs("svc")),
                gauge("a", DAY + 11, &attrs("svc")),
                gauge("d", 2 * DAY + 10, &attrs("svc")),
            ],
        );
        let reader = SqliteStore::open(&dir).unwrap();
        let names = |range, limit| {
            let found = reader.metric_names(range, limit, || false).unwrap();
            found.into_iter().map(|m| m.name).collect::<Vec<_>>()
        };
        assert_eq!(names(0..3 * DAY, 10), ["a", "b", "c", "d"]);
        assert_eq!(names(0..3 * DAY, 2), ["a", "b"]);
        assert_eq!(names(DAY..2 * DAY, 10), ["a", "c"]);
    }

    #[test]
    fn metric_names_carry_kind_and_unit() {
        use telemetry::MetricNameKind::{Counter, Gauge, Histogram, UpDownCounter};
        let hist = PointValue::Histogram {
            histogram: telemetry::Histogram {
                count: 1,
                sum: None,
                min: None,
                max: None,
                bucket_counts: vec![1],
                explicit_bounds: Vec::new(),
            },
            temporality: Temporality::Cumulative,
        };
        let with_unit = |mut p: Point, unit: &str| {
            p.unit = unit.into();
            p
        };
        let dir = stored(
            "agg_names_kinds",
            vec![
                with_unit(sum_point("c", 10, 1, true, 0), "By"),
                with_unit(sum_point("u", 10, 1, false, 0), "1"),
                with_unit(gauge("g", 10, &attrs("svc")), "s"),
                with_unit(metric("h", 10, &attrs("svc"), hist), "ms"),
                with_unit(gauge("dup", 10, &attrs("svc")), "s"),
                with_unit(sum_point("dup", 11, 1, true, 0), "s"),
            ],
        );
        let reader = SqliteStore::open(&dir).unwrap();
        let found: Vec<_> = reader
            .metric_names(0..DAY, 10, || false)
            .unwrap()
            .into_iter()
            .map(|m| (m.name, m.kind, m.unit))
            .collect();
        let entry = |name: &str, kind, unit: &str| (name.to_string(), kind, unit.to_string());
        assert_eq!(
            found,
            [
                entry("c", Counter, "By"),
                entry("dup", Gauge, "s"),
                entry("dup", Counter, "s"),
                entry("g", Gauge, "s"),
                entry("h", Histogram, "ms"),
                entry("u", UpDownCounter, "1"),
            ]
        );
    }

    #[test]
    fn p95_over_a_stored_cumulative_histogram() {
        let histogram = |time, counts: Vec<u64>| Point {
            start_time_unix_nano: 1,
            ..metric(
                "m",
                time,
                &attrs("svc"),
                PointValue::Histogram {
                    histogram: telemetry::Histogram {
                        count: counts.iter().sum(),
                        sum: None,
                        min: None,
                        max: None,
                        bucket_counts: counts,
                        explicit_bounds: vec![0.1, 0.5, 1.0],
                    },
                    temporality: Temporality::Cumulative,
                },
            )
        };
        let dir = stored(
            "agg_p95",
            vec![
                histogram(95 * SEC, vec![0, 0, 0, 0]),
                histogram(105 * SEC, vec![10, 80, 10, 0]),
            ],
        );
        let query = metric_query(100 * SEC, 110 * SEC, 10 * SEC, telemetry::Aggregation::P95);
        let value = first_values(&aggregate(&dir, &query, 100).unwrap())[0].unwrap();
        assert!((value - 0.75).abs() < 1e-9);
    }

    #[test]
    fn up_down_counter_decrease_is_read_as_last() {
        let dir = stored(
            "agg_updown",
            vec![
                sum_point("m", 105 * SEC, 10, false, 0),
                sum_point("m", 115 * SEC, 4, false, 0),
            ],
        );
        let query = metric_query(100 * SEC, 130 * SEC, 10 * SEC, telemetry::Aggregation::Last);
        let result = aggregate(&dir, &query, 100).unwrap();
        assert_eq!(first_values(&result), vec![Some(10.0), Some(4.0), None]);
    }

    #[test]
    fn aggregate_and_names_run_through_the_reader_thread() {
        let dir = temp_dir("port_aggregate");
        let store = SqliteLogStore::start(&dir).unwrap();
        write_points(
            &store,
            vec![
                gauge("m", 10, &attrs("svc")),
                gauge("m", 11, &attrs("svc")),
                gauge("other", 12, &attrs("svc")),
            ],
        );
        let query = metric_query(0, 100, 100, telemetry::Aggregation::Sum);
        let result = block_on(telemetry::MetricStore::aggregate(&store, query)).unwrap();
        assert_eq!(first_values(&result), vec![Some(6.0)]);
        let names = block_on(telemetry::MetricStore::names(&store, 0, 100, 10)).unwrap();
        let names: Vec<_> = names.into_iter().map(|m| m.name).collect();
        assert_eq!(names, ["m", "other"]);
    }

    #[test]
    fn aggregate_errors_keep_their_kind() {
        let dir = temp_dir("port_aggregate_error");
        let store = SqliteLogStore::start(&dir).unwrap();
        write_points(&store, vec![gauge("m", 10, &attrs("svc"))]);
        let query = metric_query(0, 100, 100, telemetry::Aggregation::P95);
        let err = block_on(telemetry::MetricStore::aggregate(&store, query)).unwrap_err();
        assert!(matches!(err, QueryError::InvalidQuery(_)));
    }

    #[test]
    fn a_dropped_aggregate_does_not_stop_the_reader() {
        let dir = temp_dir("port_aggregate_drop");
        let store = SqliteLogStore::start(&dir).unwrap();
        write_points(&store, vec![gauge("m", 10, &attrs("svc"))]);
        let query = metric_query(0, 100, 100, telemetry::Aggregation::Sum);
        let mut abandoned = Box::pin(telemetry::MetricStore::aggregate(&store, query.clone()));
        let polled = abandoned
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()));
        assert!(polled.is_pending());
        drop(abandoned);
        let result = block_on(telemetry::MetricStore::aggregate(&store, query)).unwrap();
        assert_eq!(first_values(&result), vec![Some(3.0)]);
    }

    #[test]
    fn a_stopped_reader_is_a_read_failure() {
        let (jobs, _) = mpsc::channel(1);
        let (reads, queue) = mpsc::channel(1);
        let store = SqliteLogStore {
            jobs,
            reads,
            data_dir: Arc::from(Path::new("/nonexistent")),
        };
        let query = metric_query(0, 100, 100, telemetry::Aggregation::Sum);
        let pending = telemetry::MetricStore::aggregate(&store, query);
        let mut pending = Box::pin(pending);
        let _ = pending
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()));
        drop(queue);
        let err = block_on(pending).unwrap_err();
        assert!(matches!(err, QueryError::ReadFailed(_)));
    }

    #[test]
    fn many_non_matching_series_do_not_hit_the_series_limit() {
        let points = (0..5)
            .map(|i| gauge("m", 10 + i, &attrs(&format!("s{i}"))))
            .collect();
        let dir = stored("agg_many_series", points);
        let mut query = metric_query(0, 100, 100, telemetry::Aggregation::Sum);
        query.attributes = vec![("service.name".into(), AnyValue::String("s3".into()))];
        let limits = MetricLimits {
            series: 2,
            ..telemetry::DEFAULT_METRIC_LIMITS
        };
        let result = SqliteStore::open(&dir)
            .unwrap()
            .aggregate_metrics(&query, limits, 100, || false)
            .unwrap();
        assert_eq!(first_values(&result), vec![Some(3.0)]);
    }
}
