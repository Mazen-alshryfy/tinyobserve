use super::*;
use std::future::Future;
use std::task::{Context, Waker};
const DAY: u64 = NANOS_PER_DAY;

/// A test folder that is removed when dropped.
pub(crate) struct TempDir(PathBuf);

impl std::ops::Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn temp_dir(name: &str) -> TempDir {
    let dir = std::env::temp_dir().join(format!("tinyobserve-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    TempDir(dir)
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
    fs::create_dir_all(&*copy).unwrap();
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

#[test]
fn failure_while_opening_stores_no_metrics() {
    let dir = temp_dir("preopen-metrics");
    let mut store = SqliteStore::open(&dir).unwrap();
    fs::create_dir(dir.join("metrics/1970-01-02.sqlite")).unwrap();
    let resource = attrs("svc");

    let result = store.append_metrics(&[gauge("m", 1, &resource), gauge("m", DAY + 1, &resource)]);
    assert!(result.is_err());

    let first = dir.join("metrics/1970-01-01.sqlite");
    if first.exists() {
        let rows: i64 = Connection::open(first)
            .unwrap()
            .query_row("SELECT count(*) FROM points", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }
}

#[test]
fn failure_while_opening_stores_no_spans() {
    let dir = temp_dir("preopen-spans");
    let mut store = SqliteStore::open(&dir).unwrap();
    fs::create_dir(dir.join("traces/1970-01-02.sqlite")).unwrap();
    let resource = attrs("svc");

    let result = store.append_traces(&[span(1, 1, &resource), span(2, DAY + 1, &resource)]);
    assert!(result.is_err());

    let first = dir.join("traces/1970-01-01.sqlite");
    if first.exists() {
        let rows: i64 = Connection::open(first)
            .unwrap()
            .query_row("SELECT count(*) FROM spans", [], |row| row.get(0))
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

#[cfg(target_os = "linux")]
#[test]
fn an_abandoned_search_on_a_locked_day_frees_the_reader() {
    use std::time::Instant;

    let dir = temp_dir("scan_abandoned_locked");
    let mut writer = SqliteStore::open(&dir).unwrap();
    writer
        .append(&[record(10, &attrs("svc")), record(DAY + 10, &attrs("svc"))])
        .unwrap();
    drop(writer);

    let day0 = dir.join("logs/1970-01-01.sqlite");
    // A WAL writer never blocks readers; a rollback-journal exclusive lock does.
    let lock = Connection::open(&day0).unwrap();
    let mode: String = lock
        .query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "delete");
    lock.execute_batch("BEGIN EXCLUSIVE").unwrap();

    let store = SqliteLogStore::start(&dir).unwrap();
    let mut cx = Context::from_waker(Waker::noop());
    let day0 = day0.canonicalize().unwrap();
    let opened = || {
        fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(|entry| fs::read_link(entry.ok()?.path()).ok())
            .filter(|target| *target == day0)
            .count()
    };
    let before = opened();

    let started = Instant::now();
    let mut abandoned = Box::pin(telemetry::LogStore::scan(&store, query(0, 100), 10, None));
    assert!(abandoned.as_mut().poll(&mut cx).is_pending());
    // The reader opens the day file only after its last cancellation check, then blocks
    // in prepare on the lock, so a new descriptor means it sits in the busy wait.
    while opened() <= before {
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the reader never opened the locked day"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        abandoned.as_mut().poll(&mut cx).is_pending(),
        "the locked search finished before it was abandoned"
    );
    drop(abandoned);

    let mut next = Box::pin(telemetry::LogStore::scan(
        &store,
        query(DAY, DAY + 100),
        10,
        None,
    ));
    // With a 1 s busy wait the reader is free about 1 s after the first poll, so a stall can
    // only fail this test; a 5 s wait can never answer within 2 s.
    let page = loop {
        let polled = next.as_mut().poll(&mut cx);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the reader is still held"
        );
        if let std::task::Poll::Ready(page) = polled {
            break page.unwrap();
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(page.records.len(), 1);
    assert_eq!(page.records[0].time_unix_nano, DAY + 10);
    drop(lock);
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

fn store_with(name: &str, times: impl IntoIterator<Item = u64>) -> (TempDir, SqliteStore) {
    let root = temp_dir(name);
    let mut store = SqliteStore::open(&root).unwrap();
    let records: Vec<_> = times.into_iter().map(|t| tagged(t, "x")).collect();
    store.append(&records).unwrap();
    (root, store)
}

#[test]
fn rows_budget_returns_a_cursor_with_an_empty_page() {
    let (_dir, store) = store_with("budget_rows", 1..=6);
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
fn search_gives_each_record_its_cursor() {
    let root = temp_dir("cursors");
    let mut store = SqliteStore::open(&root).unwrap();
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

    let page = store.search(&even, 10, None, UNLIMITED, || false).unwrap();
    assert_eq!(page.cursors.len(), page.records.len());
    for (record, cursor) in page.records.iter().zip(&page.cursors) {
        assert_eq!(cursor.time_unix_nano, record.time_unix_nano);
    }
    let rest = store
        .search(&even, 10, Some(page.cursors[0]), UNLIMITED, || false)
        .unwrap();
    assert_eq!(times(&[rest]), [4, 2]);
}

#[test]
fn examined_bytes_budget_ends_the_page() {
    let (_dir, store) = store_with("budget_examined", 1..=3);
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
    let (_dir, store) = store_with("budget_kept", 1..=3);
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
    let (_dir, store) = store_with("budget_default", 1..=5);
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
    found.sort_unstable();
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

/// Sidecars come and go with open connections, so only the day files count.
fn day_files(dir: &Path) -> Vec<String> {
    let mut found = names(dir);
    found.retain(|name| name.ends_with(".sqlite"));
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
    let root = temp_dir("drop_boundary");
    let mut store = SqliteStore::open(&root).unwrap();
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
    let root = temp_dir("drop_partial");
    let mut store = SqliteStore::open(&root).unwrap();
    let dir = logs_dir(&store);
    put_days(&dir, &[0, 8, 9, 10]);
    assert_eq!(drop_logs(&mut store, 5 * DAY, 10 * DAY), Dropped::Days(1));
    assert_eq!(mains(&dir), [8, 9, 10]);
}

#[test]
fn all_expired_is_refused_and_deletes_nothing() {
    let root = temp_dir("drop_refused");
    let mut store = SqliteStore::open(&root).unwrap();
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
    let root = temp_dir("drop_future_shield");
    let mut store = SqliteStore::open(&root).unwrap();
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
    let root = temp_dir("drop_future_kept");
    let mut store = SqliteStore::open(&root).unwrap();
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
    let root = temp_dir("drop_sidecars");
    let mut store = SqliteStore::open(&root).unwrap();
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
    let root = temp_dir("drop_orphans");
    let mut store = SqliteStore::open(&root).unwrap();
    let dir = logs_dir(&store);
    put_days(&dir, &[10]);
    put(&dir, "1970-01-01.sqlite-wal");
    put(&dir, "1970-01-01.sqlite-shm");
    assert_eq!(drop_logs(&mut store, 5 * DAY, 10 * DAY), Dropped::Days(1));
    assert_eq!(names(&dir), ["1970-01-11.sqlite"]);
}

#[test]
fn orphans_alone_are_cleaned_not_refused() {
    let root = temp_dir("drop_orphans_alone");
    let mut store = SqliteStore::open(&root).unwrap();
    let dir = logs_dir(&store);
    put(&dir, "1970-01-01.sqlite-journal");
    assert_eq!(drop_logs(&mut store, 5 * DAY, 10 * DAY), Dropped::Days(1));
    assert!(names(&dir).is_empty());
}

#[test]
fn files_not_owned_are_untouched() {
    let root = temp_dir("drop_not_owned");
    let mut store = SqliteStore::open(&root).unwrap();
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
        std::os::unix::fs::symlink(dir.join("target.bin"), dir.join("1970-01-03.sqlite")).unwrap();
    }
    let mut expected = names(&dir);
    expected.retain(|name| name != "1970-01-01.sqlite");
    assert_eq!(drop_logs(&mut store, 5 * DAY, 10 * DAY), Dropped::Days(1));
    assert_eq!(names(&dir), expected);
    assert!(dir.join("1970-01-02.sqlite").is_dir());
}

#[test]
fn owned_sidecar_beside_a_symlinked_main_is_removed_alone() {
    let root = temp_dir("drop_symlink_main");
    let mut store = SqliteStore::open(&root).unwrap();
    let dir = logs_dir(&store);
    put_days(&dir, &[10]);
    put(&dir, "1970-01-01.sqlite-wal");
    #[cfg(unix)]
    {
        put(&dir, "target.bin");
        std::os::unix::fs::symlink(dir.join("target.bin"), dir.join("1970-01-01.sqlite")).unwrap();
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
    let root = temp_dir("drop_dir_main");
    let mut store = SqliteStore::open(&root).unwrap();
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
    let root = temp_dir("drop_idempotent");
    let mut store = SqliteStore::open(&root).unwrap();
    let dir = logs_dir(&store);
    put_days(&dir, &[0, 1, 10]);
    assert_eq!(drop_logs(&mut store, 5 * DAY, 10 * DAY), Dropped::Days(2));
    assert_eq!(drop_logs(&mut store, 5 * DAY, 10 * DAY), Dropped::Days(0));
    assert_eq!(mains(&dir), [10]);
}

#[test]
fn dropped_day_is_written_fresh_after_eviction() {
    let root = temp_dir("drop_evict");
    let mut store = SqliteStore::open(&root).unwrap();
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
    let root = temp_dir("stale_wal");
    let mut store = SqliteStore::open(&root).unwrap();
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

fn leave_orphans(name: &str) -> (TempDir, SqliteStore, PathBuf) {
    let root = temp_dir(name);
    let store = SqliteStore::open(&root).unwrap();
    let dir = logs_dir(&store);
    put_days(&dir, &[10]);
    put(&dir, "1970-01-01.sqlite-wal");
    put(&dir, "1970-01-01.sqlite-shm");
    (root, store, dir)
}

#[test]
fn pass_after_an_interrupted_drop_removes_the_orphans() {
    let (_root, mut store, dir) = leave_orphans("crash_pass");
    assert_eq!(drop_logs(&mut store, 5 * DAY, 10 * DAY), Dropped::Days(1));
    assert_eq!(names(&dir), ["1970-01-11.sqlite"]);
}

#[test]
fn append_after_an_interrupted_drop_ignores_the_orphans() {
    let (_root, mut store, _) = leave_orphans("crash_append");
    let resource = attrs("svc");
    store.append(&[record(20, &resource)]).unwrap();
    assert_eq!(store.scan(0..100).unwrap(), [record(20, &resource)]);
}

#[test]
fn non_regular_sidecar_blocks_creating_the_day() {
    let root = temp_dir("sidecar_dir");
    let mut store = SqliteStore::open(&root).unwrap();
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
    let root = temp_dir("oldest_first");
    let mut store = SqliteStore::open(&root).unwrap();
    let logs = signal_dir(&store, Signal::Logs);
    let metrics = signal_dir(&store, Signal::Metrics);
    put_days(&logs, &[3, 10]);
    put_days(&metrics, &[2, 10]);
    assert_eq!(store.drop_oldest(10 * DAY).unwrap(), DroppedOldest::Day(2));
    assert_eq!(mains(&metrics), [10]);
    assert_eq!(mains(&logs), [3, 10]);
    assert_eq!(store.drop_oldest(10 * DAY).unwrap(), DroppedOldest::Day(3));
    assert_eq!(mains(&logs), [10]);
}

#[test]
fn same_day_is_removed_from_every_signal() {
    let root = temp_dir("oldest_all");
    let mut store = SqliteStore::open(&root).unwrap();
    let logs = signal_dir(&store, Signal::Logs);
    let metrics = signal_dir(&store, Signal::Metrics);
    let traces = signal_dir(&store, Signal::Traces);
    for dir in [&logs, &metrics] {
        put_days(dir, &[2, 5]);
    }
    put_days(&traces, &[5, 10]);
    assert_eq!(store.drop_oldest(10 * DAY).unwrap(), DroppedOldest::Day(2));
    assert_eq!(mains(&logs), [5]);
    assert_eq!(mains(&metrics), [5]);
    assert_eq!(mains(&traces), [5, 10]);
    assert_eq!(store.drop_oldest(10 * DAY).unwrap(), DroppedOldest::Day(5));
    assert_eq!(mains(&logs), []);
    assert_eq!(mains(&metrics), []);
    assert_eq!(mains(&traces), [10]);
}

#[test]
fn today_and_later_days_are_never_dropped() {
    let root = temp_dir("oldest_today");
    let mut store = SqliteStore::open(&root).unwrap();
    let logs = signal_dir(&store, Signal::Logs);
    let metrics = signal_dir(&store, Signal::Metrics);
    put_days(&logs, &[10, 11]);
    put_days(&metrics, &[10]);
    assert_eq!(
        store.drop_oldest(10 * DAY + 5).unwrap(),
        DroppedOldest::Nothing
    );
    assert_eq!(mains(&logs), [10, 11]);
    assert_eq!(mains(&metrics), [10]);
}

#[test]
fn missing_signal_dirs_are_skipped() {
    let root = temp_dir("oldest_missing");
    let mut store = SqliteStore::open(&root).unwrap();
    assert_eq!(store.drop_oldest(10 * DAY).unwrap(), DroppedOldest::Nothing);
}

#[test]
fn foreign_entries_of_an_old_day_stay() {
    let root = temp_dir("oldest_foreign");
    let mut store = SqliteStore::open(&root).unwrap();
    let dir = logs_dir(&store);
    put_days(&dir, &[0, 10]);
    put(&dir, "1970-01-01.sqlite.bak");
    put(&dir, "1970-01-01.txt");
    put(&dir, "1970-1-01.sqlite");
    put(&dir, "x1970-01-01.sqlite");
    put(&dir, "target.bin");
    fs::create_dir(dir.join("1970-01-01.sqlite-wal")).unwrap();
    std::os::unix::fs::symlink(dir.join("target.bin"), dir.join("1970-01-01.sqlite-shm")).unwrap();
    assert_eq!(store.drop_oldest(10 * DAY).unwrap(), DroppedOldest::Day(0));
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
    let root = temp_dir("oldest_orphans");
    let mut store = SqliteStore::open(&root).unwrap();
    let dir = logs_dir(&store);
    put_days(&dir, &[10]);
    put(&dir, "1970-01-01.sqlite-wal");
    put(&dir, "1970-01-01.sqlite-shm");
    assert_eq!(store.drop_oldest(10 * DAY).unwrap(), DroppedOldest::Day(0));
    assert_eq!(names(&dir), ["1970-01-11.sqlite"]);
}

#[test]
fn append_for_today_works_after_drop_oldest() {
    let root = temp_dir("oldest_append");
    let mut store = SqliteStore::open(&root).unwrap();
    let resource = attrs("svc");
    let today = record(10 * DAY + 1, &resource);
    store
        .append(&[record(8 * DAY, &resource), record(9 * DAY, &resource)])
        .unwrap();
    assert_eq!(
        store.drop_oldest(10 * DAY + 2).unwrap(),
        DroppedOldest::Day(8)
    );
    store.append(std::slice::from_ref(&today)).unwrap();
    assert_eq!(
        store.drop_oldest(10 * DAY + 2).unwrap(),
        DroppedOldest::Day(9)
    );
    assert_eq!(
        store.drop_oldest(10 * DAY + 2).unwrap(),
        DroppedOldest::Nothing
    );
    assert_eq!(store.scan(0..11 * DAY).unwrap(), [today]);
}

#[test]
fn forward_clock_jump_keeps_the_newest_day() {
    let root = temp_dir("oldest_clock_jump");
    let mut store = SqliteStore::open(&root).unwrap();
    let logs = signal_dir(&store, Signal::Logs);
    let metrics = signal_dir(&store, Signal::Metrics);
    put_days(&logs, &[8, 9, 10]);
    put_days(&metrics, &[9]);
    let now = 1000 * DAY;
    assert_eq!(store.drop_oldest(now).unwrap(), DroppedOldest::Day(8));
    assert_eq!(store.drop_oldest(now).unwrap(), DroppedOldest::Day(9));
    assert_eq!(store.drop_oldest(now).unwrap(), DroppedOldest::Refused(10));
    assert_eq!(store.drop_oldest(now).unwrap(), DroppedOldest::Refused(10));
    assert_eq!(mains(&logs), [10]);
    assert_eq!(mains(&metrics), []);
}

#[test]
fn yesterday_is_deleted_right_after_midnight() {
    let root = temp_dir("oldest_yesterday");
    let mut store = SqliteStore::open(&root).unwrap();
    let logs = signal_dir(&store, Signal::Logs);
    put_days(&logs, &[3, 9]);
    let now = 10 * DAY + 5;
    assert_eq!(store.drop_oldest(now).unwrap(), DroppedOldest::Day(3));
    assert_eq!(store.drop_oldest(now).unwrap(), DroppedOldest::Day(9));
    assert_eq!(store.drop_oldest(now).unwrap(), DroppedOldest::Nothing);
    assert_eq!(mains(&logs), []);
}

#[test]
fn newest_day_two_days_behind_is_refused() {
    let root = temp_dir("oldest_two_behind");
    let mut store = SqliteStore::open(&root).unwrap();
    let logs = signal_dir(&store, Signal::Logs);
    put_days(&logs, &[3, 8]);
    let now = 10 * DAY + 5;
    assert_eq!(store.drop_oldest(now).unwrap(), DroppedOldest::Day(3));
    assert_eq!(store.drop_oldest(now).unwrap(), DroppedOldest::Refused(8));
    assert_eq!(mains(&logs), [8]);
}

#[test]
fn orphan_only_oldest_day_does_not_count_as_newest() {
    let root = temp_dir("oldest_orphan_newest");
    let mut store = SqliteStore::open(&root).unwrap();
    let dir = logs_dir(&store);
    put_days(&dir, &[5]);
    put(&dir, "1970-01-01.sqlite-wal");
    let now = 1000 * DAY;
    assert_eq!(store.drop_oldest(now).unwrap(), DroppedOldest::Day(0));
    assert_eq!(store.drop_oldest(now).unwrap(), DroppedOldest::Refused(5));
    assert_eq!(names(&dir), ["1970-01-06.sqlite"]);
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
    fs::create_dir_all(&*dir).unwrap();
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
    let root = temp_dir("port_drop");
    let store = SqliteLogStore::start(&root).unwrap();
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
    let root = temp_dir("port_oldest");
    let store = SqliteLogStore::start(&root).unwrap();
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
fn port_drops_yesterday_right_after_midnight() {
    let root = temp_dir("port_yesterday");
    let store = SqliteLogStore::start(&root).unwrap();
    let resource = attrs("svc");
    let records = vec![record(9 * DAY + 1, &resource)];
    block_on(telemetry::LogStore::append(&store, records)).unwrap();

    let now = 10 * DAY + 5;
    assert!(block_on(telemetry::PartitionStore::drop_oldest_day(&store, now)).unwrap());
    assert!(!block_on(telemetry::PartitionStore::drop_oldest_day(&store, now)).unwrap());
}

#[test]
fn port_refuses_the_newest_day_after_a_clock_jump() {
    let root = temp_dir("port_clock_jump");
    let store = SqliteLogStore::start(&root).unwrap();
    let resource = attrs("svc");
    let now = 1000 * DAY;
    let records = vec![
        record(9 * DAY + 1, &resource),
        record(10 * DAY + 1, &resource),
    ];
    block_on(telemetry::LogStore::append(&store, records)).unwrap();

    assert!(block_on(telemetry::PartitionStore::drop_oldest_day(&store, now)).unwrap());
    assert!(!block_on(telemetry::PartitionStore::drop_oldest_day(&store, now)).unwrap());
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
    let root = temp_dir("port_refused");
    let store = SqliteLogStore::start(&root).unwrap();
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

    let root = temp_dir("drop_stress");

    let store = SqliteLogStore::start(&root).unwrap();
    let now: u64 = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        .try_into()
        .unwrap();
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
fn summaries_round_trip() {
    let summary = |quantiles| {
        PointValue::Summary(telemetry::Summary {
            count: 3,
            sum: 4.5,
            quantiles,
        })
    };
    round_trip(
        "metric_summary_some",
        summary(vec![(0.5, 1.0), (0.99, 2.5), (1.0, f64::INFINITY)]),
    );
    round_trip("metric_summary_none", summary(Vec::new()));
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
fn read_back_metric_attributes_are_sorted_by_key() {
    let dir = temp_dir("metric_attr_sorted");
    let store = SqliteLogStore::start(&dir).unwrap();
    let resource: Arc<[KeyValue]> = vec![
        kv("z", None),
        kv("service.name", Some(AnyValue::String("svc".into()))),
        kv("a", None),
    ]
    .into();
    let mut point = gauge("m", 10, &resource);
    point.attributes = vec![
        kv("c", Some(AnyValue::Int(3))),
        kv("a", Some(AnyValue::Int(1))),
        kv("b", Some(AnyValue::Int(2))),
    ];
    write_points(&store, vec![point]);
    let points = read_points(&dir, 100);
    assert_eq!(points.len(), 1);
    assert_eq!(
        points[0].attributes,
        [
            kv("a", Some(AnyValue::Int(1))),
            kv("b", Some(AnyValue::Int(2))),
            kv("c", Some(AnyValue::Int(3))),
        ]
    );
    assert_eq!(
        *points[0].resource_attributes,
        [
            kv("a", None),
            kv("service.name", Some(AnyValue::String("svc".into()))),
            kv("z", None),
        ]
    );
}

#[test]
fn corrupt_histogram_buckets_fail_the_read() {
    let point = metric(
        "m",
        10,
        &attrs("svc"),
        PointValue::Histogram {
            histogram: telemetry::Histogram {
                count: 3,
                sum: None,
                min: None,
                max: None,
                bucket_counts: vec![1, 2, 0],
                explicit_bounds: vec![0.5, 1.5],
            },
            temporality: Temporality::Delta,
        },
    );
    let dir = stored("metric_hist_corrupt", vec![point]);
    // The blob declares a 3-byte packed bucket_counts, which cannot hold one fixed64 count.
    let changed = Connection::open(dir.join("metrics").join("1970-01-01.sqlite"))
        .unwrap()
        .execute("UPDATE points SET value = x'3203010203'", [])
        .unwrap();
    assert_eq!(changed, 1);
    let err = SqliteStore::open(&dir)
        .unwrap()
        .scan_metrics(0..100)
        .unwrap_err();
    assert!(matches!(err, Error::Decode(_)), "{err}");
    assert!(err.to_string().contains("bucket_counts"), "{err}");
    let query = metric_query(0, 100, 100, telemetry::Aggregation::P95);
    let err = aggregate(&dir, &query, 100).unwrap_err();
    assert!(matches!(err, Error::Decode(_)), "{err}");
    assert!(err.to_string().contains("bucket_counts"), "{err}");
}

#[test]
fn mismatched_histogram_bucket_counts_fail_read_and_aggregation() {
    let point = metric(
        "m",
        10,
        &attrs("svc"),
        PointValue::Histogram {
            histogram: telemetry::Histogram {
                count: 3,
                sum: None,
                min: None,
                max: None,
                bucket_counts: vec![1, 2],
                explicit_bounds: vec![0.5, 1.5],
            },
            temporality: Temporality::Delta,
        },
    );
    let dir = stored("metric_hist_mismatched_buckets", vec![point]);
    let scan_err = SqliteStore::open(&dir)
        .unwrap()
        .scan_metrics(0..100)
        .unwrap_err();
    assert!(
        scan_err.to_string().contains("`m`"),
        "error should name metric: {scan_err}"
    );
    assert!(
        scan_err.to_string().contains("2 bucket counts for 2 bounds"),
        "unexpected error: {scan_err}"
    );
    let query = metric_query(0, 100, 100, telemetry::Aggregation::P95);
    let agg_err = aggregate(&dir, &query, 100).unwrap_err();
    assert_eq!(agg_err.to_string(), scan_err.to_string());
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
    let before = day_files(&traces);
    let reader = SqliteStore::open(&dir).unwrap();
    assert!(reader.trace(&[1; 16], || false).unwrap().is_some());
    assert_eq!(day_files(&traces), before);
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

    let ok = open_read_only(&path, &Deadline::new(Duration::from_mins(1))).unwrap();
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

fn tspan(trace: u8, id: u8, start: u64, end: u64, status: i32, resource: &Arc<[KeyValue]>) -> Span {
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
        attributes: Vec::new(),
        errors_only: false,
    }
}

fn trace_store(name: &str, spans: Vec<Span>) -> (TempDir, SqliteStore) {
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
    let (_dir, store) = trace_store(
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
fn trace_search_gives_each_trace_its_cursor() {
    let r = attrs("svc");
    let (_dir, store) = trace_store(
        "ts_cursors",
        vec![
            tspan(1, 1, 40, 41, 0, &r),
            tspan(2, 1, 30, 31, 0, &r),
            tspan(3, 1, 20, 21, 0, &r),
            tspan(4, 1, 10, 11, 0, &r),
        ],
    );

    let page = store
        .search_traces(&tquery(0, 100), 10, None, WIDE, || false)
        .unwrap();
    assert_eq!(page.cursors.len(), page.traces.len());
    for (summary, cursor) in page.traces.iter().zip(&page.cursors) {
        assert_eq!(cursor.time_unix_nano, summary.start_unix_nano);
    }
    let rest = store
        .search_traces(&tquery(0, 100), 10, Some(page.cursors[0]), WIDE, || false)
        .unwrap();
    assert_eq!(trace_ids(&[rest]), [2, 3, 4]);
}

#[test]
fn equal_rowids_across_days_page_without_gap_or_duplicate() {
    let r = attrs("svc");
    let (_dir, store) = trace_store(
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
    let (_dir, store) = trace_store(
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
    let (_dir, store) = trace_store(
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
    let (_dir, store) = trace_store(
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
    let (_dir, store) = trace_store(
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
    let (_dir, store) = trace_store(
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
    let (_dir, store) = trace_store(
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
    let (_dir, store) = trace_store(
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

fn with_x(span: Span, value: &str) -> Span {
    Span {
        attributes: vec![kv("x", Some(AnyValue::String(value.into())))],
        ..span
    }
}

fn x_is(value: &str) -> TraceQuery {
    TraceQuery {
        attributes: vec![("x".into(), AnyValue::String(value.into()))],
        ..tquery(0, 100)
    }
}

#[test]
fn an_attribute_must_hold_on_the_same_span_as_the_service() {
    let (_dir, store) = trace_store(
        "ts_attr_same_span",
        vec![
            with_x(tspan(1, 1, 10, 11, 0, &attrs("a")), "1"),
            Span {
                attributes: Vec::new(),
                ..tspan(1, 2, 20, 21, 0, &attrs("b"))
            },
        ],
    );
    let ids = |query: &TraceQuery| trace_ids(&trace_pages(&store, query, 10, WIDE));
    let on_b = TraceQuery {
        service: Some("b".into()),
        ..x_is("1")
    };
    assert!(ids(&on_b).is_empty());
    assert_eq!(ids(&x_is("1")), [1]);
    let on_a = TraceQuery {
        service: Some("a".into()),
        ..x_is("1")
    };
    assert_eq!(ids(&on_a), [1]);
}

#[test]
fn an_attribute_filter_pages_and_ignores_non_matching_spans_above_the_cursor() {
    let r = attrs("svc");
    let (_dir, store) = trace_store(
        "ts_attr_paging",
        vec![
            Span {
                attributes: Vec::new(),
                ..tspan(1, 1, 30, 31, 0, &r)
            },
            with_x(tspan(2, 1, 20, 21, 0, &r), "1"),
            with_x(tspan(1, 2, 10, 11, 0, &r), "1"),
        ],
    );
    let pages = trace_pages(&store, &x_is("1"), 1, WIDE);
    assert_eq!(trace_ids(&pages), [2, 1]);
}

#[test]
fn a_resource_attribute_is_not_a_span_attribute() {
    let mut resource = vec![kv("x", Some(AnyValue::String("1".into())))];
    resource.push(kv("service.name", Some(AnyValue::String("svc".into()))));
    let (_dir, store) = trace_store(
        "ts_attr_resource",
        vec![tspan(1, 1, 10, 11, 0, &Arc::from(resource))],
    );
    assert!(trace_ids(&trace_pages(&store, &x_is("1"), 10, WIDE)).is_empty());
}

fn big_x(trace: u8, id: u8, start: u64) -> Span {
    with_x(
        tspan(trace, id, start, start + 1, 0, &attrs("svc")),
        &"1".repeat(10_000),
    )
}

#[test]
fn span_attributes_are_charged_to_the_byte_budget_only_when_filtered() {
    let (_dir, store) = trace_store("ts_attr_bytes", vec![big_x(1, 1, 10), big_x(2, 1, 20)]);
    let budget = Budget {
        examined_bytes: 5_000,
        ..WIDE
    };
    let filtered = TraceQuery {
        attributes: vec![("x".into(), AnyValue::String("1".repeat(10_000)))],
        ..tquery(0, 100)
    };
    let pages = trace_pages(&store, &filtered, 10, budget);
    assert_eq!(trace_ids(&pages), [2, 1]);
    assert!(pages.len() > 1);
    let pages = trace_pages(&store, &tquery(0, 100), 10, budget);
    assert_eq!(trace_ids(&pages), [2, 1]);
    assert_eq!(pages.len(), 1);
}

#[test]
fn the_cursor_lookback_charges_span_attributes_when_filtered() {
    let (_dir, store) = trace_store(
        "ts_attr_lookback",
        vec![
            big_x(1, 1, 30),
            with_x(tspan(1, 2, 10, 11, 0, &attrs("svc")), &"1".repeat(10_000)),
        ],
    );
    let budget = Budget {
        examined_bytes: 15_000,
        ..WIDE
    };
    let after = Some(Cursor {
        time_unix_nano: 30,
        sequence: 1,
    });
    let first = |query: &TraceQuery| {
        store
            .search_traces(query, 10, after, budget, || false)
            .unwrap()
    };
    let filtered = TraceQuery {
        attributes: vec![("x".into(), AnyValue::String("1".repeat(10_000)))],
        ..tquery(0, 100)
    };
    let page = first(&filtered);
    assert!(page.traces.is_empty());
    assert!(page.next.is_some());
    let page = first(&tquery(0, 100));
    assert!(page.traces.is_empty());
    assert_eq!(page.next, None);
}

#[test]
fn a_trace_bigger_than_the_row_budget_still_progresses() {
    let r = attrs("svc");
    let mut spans: Vec<_> = (1..=5)
        .map(|n| tspan(1, n, u64::from(n), 50, 0, &r))
        .collect();
    spans.push(tspan(2, 1, 0, 1, 0, &r));
    let (_dir, store) = trace_store("ts_big", spans);
    let budget = Budget { rows: 2, ..WIDE };
    let pages = trace_pages(&store, &tquery(0, 100), 10, budget);
    assert_eq!(trace_ids(&pages), [1, 2]);
    assert_eq!(pages[0].traces[0].span_count, 5);
}

#[test]
fn cancelling_at_any_point_returns_nothing_or_the_whole_page() {
    let r = attrs("svc");
    let (_dir, store) = trace_store(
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
    let (_dir, store) = trace_store(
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
    let before = day_files(&traces);
    let pages = trace_pages(&store, &tquery(0, DAY), 10, WIDE);
    assert_eq!(trace_ids(&pages), [1]);
    assert_eq!(day_files(&traces), before);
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

fn summary_point(time: u64, count: u64) -> Point {
    Point {
        start_time_unix_nano: 1,
        ..metric(
            "m",
            time,
            &attrs("svc"),
            PointValue::Summary(telemetry::Summary {
                count,
                sum: count as f64,
                quantiles: Vec::new(),
            }),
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

fn stored(name: &str, points: Vec<Point>) -> TempDir {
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
        for (offset, value) in [(2, 10 + k.cast_signed()), (7, 40 + 3 * k.cast_signed())] {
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
        assert_eq!(
            one,
            vec![wide[usize::try_from(k).unwrap()]],
            "{aggregation:?} step {k}"
        );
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
            let value = value.cast_unsigned();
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
        .map(|i| counter_point(DAY - 25 * SEC + i * 10 * SEC, i.cast_signed() * 100))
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
fn summary_rate_baseline_is_found_in_the_previous_day_file() {
    let dir = stored(
        "agg_summary_baseline_prev",
        vec![
            summary_point(DAY - 5 * SEC, 100),
            summary_point(DAY + 5 * SEC, 150),
            summary_point(DAY + 15 * SEC, 250),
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
fn metric_names_count_distinct_series_across_days() {
    let dir = stored(
        "agg_names_series",
        vec![
            gauge("a", 10, &attrs("s1")),
            gauge("a", 11, &attrs("s1")),
            gauge("a", 12, &attrs("s2")),
            gauge("b", 13, &attrs("s1")),
            gauge("a", DAY + 10, &attrs("s1")),
            gauge("a", DAY + 11, &attrs("s3")),
            gauge("c", DAY + 12, &attrs("s1")),
        ],
    );
    let reader = SqliteStore::open(&dir).unwrap();
    let counts = |range, limit| {
        let found = reader.metric_names(range, limit, || false).unwrap();
        found
            .into_iter()
            .map(|m| (m.name, m.series))
            .collect::<Vec<_>>()
    };
    let pair = |name: &str, series| (name.to_string(), series);
    assert_eq!(counts(0..DAY, 10), [pair("a", 2), pair("b", 1)]);
    assert_eq!(
        counts(0..2 * DAY, 10),
        [pair("a", 3), pair("b", 1), pair("c", 1)]
    );
    assert_eq!(counts(DAY..2 * DAY, 10), [pair("a", 2), pair("c", 1)]);
    assert_eq!(counts(0..2 * DAY, 2), [pair("a", 3), pair("b", 1)]);
}

#[test]
fn metric_names_merge_by_bytes_and_split_kinds_across_days() {
    let dir = stored(
        "agg_names_merge",
        vec![
            gauge("z", 10, &attrs("s1")),
            gauge("é", 11, &attrs("s1")),
            gauge("k", 12, &attrs("s1")),
            sum_point("k", DAY + 10, 1, true, 0),
            gauge("é", DAY + 11, &attrs("s2")),
        ],
    );
    let reader = SqliteStore::open(&dir).unwrap();
    let found: Vec<_> = reader
        .metric_names(0..2 * DAY, 10, || false)
        .unwrap()
        .into_iter()
        .map(|m| (m.name, m.kind, m.series))
        .collect();
    let entry = |name: &str, kind, series| (name.to_string(), kind, series);
    assert_eq!(
        found,
        [
            entry("k", telemetry::MetricNameKind::Gauge, 1),
            entry("k", telemetry::MetricNameKind::Counter, 1),
            entry("z", telemetry::MetricNameKind::Gauge, 1),
            entry("é", telemetry::MetricNameKind::Gauge, 2),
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

fn put_bytes(dir: &Path, file: &str, len: usize) {
    fs::write(dir.join(file), vec![b'x'; len]).unwrap();
}

#[test]
fn stored_bytes_counts_owned_files_only() {
    let root = temp_dir("stored_bytes_owned");
    let store = SqliteStore::open(&root).unwrap();
    let logs = logs_dir(&store);
    put_bytes(&logs, "2026-01-01.sqlite", 10);
    put_bytes(&logs, "2026-01-01.sqlite-wal", 5);
    put_bytes(&logs, "2026-01-01.sqlite-shm", 3);
    put_bytes(&logs, "notes.txt", 100);
    fs::create_dir(logs.join("2026-01-02.sqlite")).unwrap();
    put_bytes(&store.root.join("traces"), "2026-01-01.sqlite", 7);
    assert_eq!(store.stored_bytes().unwrap(), [18, 0, 7]);
}

#[cfg(unix)]
#[test]
fn stored_bytes_ignores_symlinks_named_like_day_files() {
    let dir = temp_dir("stored_bytes_symlink");
    let store = SqliteStore::open(&dir).unwrap();
    let logs = logs_dir(&store);
    fs::create_dir_all(&*dir).unwrap();
    put_bytes(&dir, "external", 1000);
    for name in ["2026-01-01.sqlite", "2026-01-01.sqlite-wal"] {
        std::os::unix::fs::symlink(dir.join("external"), logs.join(name)).unwrap();
    }
    assert_eq!(store.stored_bytes().unwrap(), [0, 0, 0]);
}

#[test]
fn stored_bytes_includes_future_days() {
    let root = temp_dir("stored_bytes_future");
    let store = SqliteStore::open(&root).unwrap();
    put_bytes(
        &logs_dir(&store),
        &format!("{}.sqlite", day_name(100_000)),
        9,
    );
    assert_eq!(store.stored_bytes().unwrap(), [9, 0, 0]);
}

#[test]
fn stored_bytes_follows_a_dropped_day() {
    let root = temp_dir("stored_bytes_drop");
    let mut store = SqliteStore::open(&root).unwrap();
    let dir = logs_dir(&store);
    put_bytes(&dir, &format!("{}.sqlite", day_name(1)), 10);
    put_bytes(&dir, &format!("{}.sqlite-wal", day_name(1)), 4);
    put_bytes(&dir, &format!("{}.sqlite", day_name(2)), 20);
    assert_eq!(store.stored_bytes().unwrap(), [34, 0, 0]);
    assert_eq!(drop_logs(&mut store, 2 * DAY, 10 * DAY), Dropped::Days(1));
    assert_eq!(store.stored_bytes().unwrap(), [20, 0, 0]);
}

#[test]
fn stored_bytes_through_the_port_follow_appends_and_retention() {
    let dir = temp_dir("stored_bytes_port");
    let store = SqliteLogStore::start(&dir).unwrap();
    let logs_bytes = || block_on(telemetry::StoredSize::stored_bytes(&store)).unwrap()[0];
    let resource = attrs("svc");
    let records = vec![record(10 * DAY + 1, &resource)];
    block_on(telemetry::LogStore::append(&store, records)).unwrap();
    let before = logs_bytes();
    assert!(before > 0);

    put_bytes(&dir.join("logs"), &format!("{}.sqlite", day_name(1)), 123);
    assert_eq!(logs_bytes(), before + 123);

    // Dropping closes connections, which checkpoints the WAL, so compare with the disk.
    drop_through_port(&store, 5 * DAY, 10 * DAY + 2).unwrap();
    let on_disk: u64 = fs::read_dir(dir.join("logs"))
        .unwrap()
        .map(|entry| entry.unwrap().metadata().unwrap().len())
        .sum();
    assert_eq!(logs_bytes(), on_disk);
    assert!(
        !dir.join("logs")
            .join(format!("{}.sqlite", day_name(1)))
            .exists()
    );
}

#[test]
fn full_reader_queue_rejects_a_stored_size_read() {
    let (jobs, _) = mpsc::channel(1);
    let (reads, _queue) = mpsc::channel(1);
    let (reply, _) = oneshot::channel();
    reads.try_send(Read::StoredBytes(reply)).unwrap();
    let store = SqliteLogStore {
        jobs,
        reads,
        data_dir: Arc::from(Path::new(".")),
    };
    assert!(matches!(
        block_on(telemetry::StoredSize::stored_bytes(&store)),
        Err(QueryError::StorageUnavailable)
    ));
}

fn log_count_query(start: u64, end: u64, by: &[&str]) -> LogCountQuery {
    LogCountQuery {
        query: Query {
            start_unix_nano: start,
            end_unix_nano: end,
            service: None,
            min_severity_number: None,
            attributes: Vec::new(),
            text: None,
        },
        by: by.iter().map(|key| (*key).to_owned()).collect(),
    }
}

fn append_logs(store: &SqliteLogStore, records: Vec<LogRecord>) {
    block_on(telemetry::LogStore::append(store, records)).unwrap();
}

type Counted = Vec<(Option<String>, u64)>;

fn counted(store: &SqliteLogStore, query: LogCountQuery) -> Result<Counted, QueryError> {
    let mut groups: Counted = block_on(telemetry::LogStore::count(store, query))?
        .into_iter()
        .map(|g| {
            let label = g.labels.first().and_then(|(_, value)| match value {
                Some(AnyValue::String(text)) => Some(text.clone()),
                _ => None,
            });
            (label, g.count)
        })
        .collect();
    groups.sort();
    Ok(groups)
}

#[test]
fn counts_span_day_files_with_filters_and_groups() {
    let dir = temp_dir("count_logs");
    let store = SqliteLogStore::start(&dir).unwrap();
    let (a, b) = (attrs("a"), attrs("b"));
    let mut quiet = record(DAY + 20, &a);
    quiet.severity_number = 5;
    append_logs(
        &store,
        vec![record(10, &a), record(20, &a), record(DAY + 10, &b), quiet],
    );
    let all = log_count_query(0, 2 * DAY, &["service.name"]);
    assert_eq!(
        counted(&store, all.clone()).unwrap(),
        vec![(Some("a".into()), 3), (Some("b".into()), 1)]
    );

    let mut loud = all.clone();
    loud.query.min_severity_number = Some(9);
    assert_eq!(
        counted(&store, loud).unwrap(),
        vec![(Some("a".into()), 2), (Some("b".into()), 1)]
    );

    let mut only_b = all;
    only_b.query.service = Some("b".into());
    assert_eq!(
        counted(&store, only_b).unwrap(),
        vec![(Some("b".into()), 1)]
    );

    let mut text = log_count_query(0, 2 * DAY, &[]);
    text.query.text = Some("MSG 8640".into());
    assert_eq!(counted(&store, text).unwrap(), vec![(None, 2)]);
}

#[test]
fn count_range_is_half_open() {
    let dir = temp_dir("count_logs_range");
    let store = SqliteLogStore::start(&dir).unwrap();
    let r = attrs("a");
    append_logs(&store, vec![record(10, &r), record(20, &r)]);
    let count = |start, end| counted(&store, log_count_query(start, end, &[])).unwrap();
    assert_eq!(count(10, 20), vec![(None, 1)]);
    assert_eq!(count(10, 21), vec![(None, 2)]);
    assert!(count(11, 20).is_empty());
}

#[test]
fn too_many_count_groups_are_refused() {
    let dir = temp_dir("count_logs_groups");
    let store = SqliteLogStore::start(&dir).unwrap();
    let records = (0..=telemetry::MAX_LOG_GROUPS)
        .map(|n| record(10, &attrs(&n.to_string())))
        .collect();
    append_logs(&store, records);
    let err = counted(&store, log_count_query(0, DAY, &["service.name"])).unwrap_err();
    assert!(matches!(err, QueryError::InvalidQuery(_)));
}

#[test]
fn an_interrupted_count_times_out_and_the_reader_survives() {
    let dir = temp_dir("count_logs_timeout");
    let store = SqliteLogStore::start_with(&dir, Duration::ZERO).unwrap();
    let r = attrs("a");
    append_logs(&store, (0..5000).map(|n| record(10 + n, &r)).collect());
    let err = counted(&store, log_count_query(0, DAY, &[])).unwrap_err();
    assert!(matches!(err, QueryError::TimedOut));
    let empty = block_on(telemetry::MetricStore::names(&store, 5 * DAY, 6 * DAY, 10));
    assert!(empty.unwrap().is_empty());
}

#[test]
#[ignore = "cost measurement, run with --release --ignored --nocapture"]
fn count_logs_cost() {
    const STEP: u64 = 10_000_000;
    let dir = temp_dir("count_logs_cost");
    let mut store = SqliteStore::open(&dir).unwrap();
    let resources: Vec<Arc<[KeyValue]>> = ["api", "db", "web"]
        .map(|service| {
            Arc::from(vec![
                kv("service.name", Some(AnyValue::String(service.into()))),
                kv("host.name", Some(AnyValue::String("host-1".into()))),
            ])
        })
        .to_vec();
    let records: Vec<_> = (0..360_000u64)
        .map(|n| {
            let mut r = record(DAY + n * STEP, &resources[usize::try_from(n).unwrap() % 3]);
            r.severity_number = if n % 20 == 0 { 17 } else { 9 };
            r.body = Some(AnyValue::String(format!("{n:0>8} {}", "x".repeat(111))));
            r.attributes = vec![
                kv("http.status", Some(AnyValue::Int(200))),
                kv("path", Some(AnyValue::String("/v1/items".into()))),
                kv("user", Some(AnyValue::String(format!("u{}", n % 50)))),
            ];
            r
        })
        .collect();
    for batch in records.chunks(1000) {
        store.append(batch).unwrap();
    }
    let last = records.last().unwrap().time_unix_nano;

    for (filtered, label) in [(true, "service+severity"), (false, "no filters")] {
        for seconds in [60, 300, 3600] {
            let mut query = log_count_query(last + 1 - seconds * 1_000_000_000, last + 1, &[]);
            if filtered {
                query.query.service = Some("api".into());
                query.query.min_severity_number = Some(17);
                query.by = vec!["service.name".into()];
            }
            let mut millis = Vec::new();
            let mut matched = 0;
            for _ in 0..3 {
                let started = std::time::Instant::now();
                let groups = store.reader().count_logs(&query, || false).unwrap();
                millis.push(started.elapsed().as_secs_f64() * 1000.0);
                matched = groups.iter().map(|g| g.count).sum::<u64>();
            }
            millis.sort_by(f64::total_cmp);
            println!(
                "{label}: window {seconds}s, rows {}, matched {matched}, median {:.1} ms",
                seconds * 100,
                millis[1]
            );
        }
    }
}

fn with_tags(time: u64, resource: &Arc<[KeyValue]>, attributes: Vec<KeyValue>) -> Point {
    Point {
        attributes,
        ..metric("m", time, resource, PointValue::Gauge(Number::Int(3)))
    }
}

fn text(value: &str) -> Option<AnyValue> {
    Some(AnyValue::String(value.into()))
}

fn tag_summary(tags: &telemetry::MetricTags) -> Vec<(String, telemetry::TagKind, u64)> {
    tags.tags
        .iter()
        .map(|t| (t.key.clone(), t.kind, t.value_count))
        .collect()
}

#[test]
fn metric_tags_count_a_series_once_across_days() {
    use telemetry::TagKind::{Point, Resource};
    let dir = stored(
        "tags_days",
        vec![
            gauge("m", 10, &attrs("svc")),
            gauge("m", DAY + 10, &attrs("svc")),
        ],
    );
    let reader = SqliteStore::open(&dir).unwrap();
    let tags = reader
        .metric_tags("m", 0..2 * DAY, 20, 1 << 20, || false)
        .unwrap();
    assert_eq!(tags.series, 1);
    assert_eq!(
        tag_summary(&tags),
        [("a".into(), Point, 1), ("service.name".into(), Resource, 1)]
    );
}

#[test]
fn metric_tags_keep_resource_and_point_apart() {
    use telemetry::TagKind::{Point, Resource};
    let resource: Arc<[KeyValue]> = Arc::from(vec![kv("k", text("r"))]);
    let dir = stored(
        "tags_kinds",
        vec![with_tags(10, &resource, vec![kv("k", text("p"))])],
    );
    let tags = SqliteStore::open(&dir)
        .unwrap()
        .metric_tags("m", 0..DAY, 20, 1 << 20, || false)
        .unwrap();
    assert_eq!(
        tag_summary(&tags),
        [("k".into(), Resource, 1), ("k".into(), Point, 1)]
    );
}

#[test]
fn metric_tags_list_most_series_first_and_cap_values() {
    let resource = attrs("svc");
    let point = |b: i64, a: &str| {
        with_tags(
            10,
            &resource,
            vec![kv("a", text(a)), kv("b", Some(AnyValue::Int(b)))],
        )
    };
    let dir = stored(
        "tags_cap",
        vec![point(1, "x"), point(2, "x"), point(3, "z"), point(4, "y")],
    );
    let tags = SqliteStore::open(&dir)
        .unwrap()
        .metric_tags("m", 0..DAY, 2, 1 << 20, || false)
        .unwrap();
    assert_eq!(tags.series, 4);
    let a = tags.tags.iter().find(|t| t.key == "a").unwrap();
    assert_eq!(a.value_count, 3);
    let listed: Vec<_> = a
        .values
        .iter()
        .map(|v| (v.value.clone(), v.series))
        .collect();
    assert_eq!(
        listed,
        [
            (AnyValue::String("x".into()), 2),
            (AnyValue::String("y".into()), 1)
        ]
    );
    assert_eq!(tags.tags[0].key, "b");
}

#[test]
fn metric_tags_of_unknown_metric_are_empty() {
    let dir = stored("tags_unknown", vec![gauge("m", 10, &attrs("svc"))]);
    let reader = SqliteStore::open(&dir).unwrap();
    assert_eq!(
        reader
            .metric_tags("other", 0..DAY, 20, 1 << 20, || false)
            .unwrap(),
        telemetry::MetricTags::default()
    );
    assert_eq!(
        reader
            .metric_tags("m", 5 * DAY..6 * DAY, 20, 1 << 20, || false)
            .unwrap(),
        telemetry::MetricTags::default()
    );
}

#[test]
fn metric_tags_refuse_to_outgrow_the_byte_budget() {
    let dir = stored("tags_budget", vec![gauge("m", 10, &attrs("svc"))]);
    let err = SqliteStore::open(&dir)
        .unwrap()
        .metric_tags("m", 0..DAY, 20, 1, || false)
        .unwrap_err();
    assert!(matches!(err, Error::Query(QueryError::InvalidQuery(_))));
}

#[test]
fn metric_without_attributes_has_a_series_and_no_tags() {
    let bare: Arc<[KeyValue]> = Arc::from(vec![]);
    let dir = stored("tags_bare", vec![with_tags(10, &bare, Vec::new())]);
    let tags = SqliteStore::open(&dir)
        .unwrap()
        .metric_tags("m", 0..DAY, 20, 1 << 20, || false)
        .unwrap();
    assert_eq!(tags.series, 1);
    assert!(tags.tags.is_empty());
}

#[test]
fn metric_tags_keep_large_ints_exact() {
    let big = (1i64 << 53) + 1;
    let dir = stored(
        "tags_big_int",
        vec![with_tags(
            10,
            &attrs("svc"),
            vec![kv("n", Some(AnyValue::Int(big)))],
        )],
    );
    let tags = SqliteStore::open(&dir)
        .unwrap()
        .metric_tags("m", 0..DAY, 20, 1 << 20, || false)
        .unwrap();
    let n = tags.tags.iter().find(|t| t.key == "n").unwrap();
    assert_eq!(n.values[0].value, AnyValue::Int(big));
}

#[test]
fn cancelled_metric_tags_are_empty() {
    let dir = stored("tags_cancelled", vec![gauge("m", 10, &attrs("svc"))]);
    let tags = SqliteStore::open(&dir)
        .unwrap()
        .metric_tags("m", 0..DAY, 20, 1 << 20, || true)
        .unwrap();
    assert_eq!(tags, telemetry::MetricTags::default());
}
