use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use tinyobserve_telemetry::{AnyValue, Number, PointValue};

use super::*;
use crate::NANOS_PER_DAY as DAY;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tinyobserve-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

fn resource() -> Arc<[KeyValue]> {
    Arc::from(vec![KeyValue {
        key: "service.name".into(),
        value: Some(AnyValue::String("svc".into())),
    }])
}

fn log(time: u64) -> LogRecord {
    LogRecord {
        time_unix_nano: time,
        observed_time_unix_nano: time + 1,
        severity_number: 9,
        severity_text: "INFO".into(),
        body: Some(AnyValue::String(format!("msg {time}"))),
        attributes: Vec::new(),
        resource_attributes: resource(),
        scope_name: "scope".into(),
        scope_version: "1.0".into(),
        trace_id: vec![1; 16],
        span_id: vec![2; 8],
        flags: 1,
    }
}

fn two_day_logs() -> Vec<LogRecord> {
    [10, 20, 30, 2 * DAY + 10, 2 * DAY + 20, 2 * DAY + 30]
        .into_iter()
        .map(log)
        .collect()
}

fn point(time: u64) -> Point {
    Point {
        name: "m".into(),
        unit: "1".into(),
        resource_attributes: resource(),
        attributes: Vec::new(),
        start_time_unix_nano: time - 1,
        time_unix_nano: time,
        flags: 0,
        value: PointValue::Gauge(Number::Int(3)),
    }
}

fn two_day_points() -> Vec<Point> {
    [10, 20, 2 * DAY + 10, 2 * DAY + 20]
        .into_iter()
        .map(point)
        .collect()
}

fn day_conn(store: &SqliteStore, signal: Signal, at: u64) -> Connection {
    Connection::open(store.path(signal, &day(at))).unwrap()
}

fn count(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
        row.get(0)
    })
    .unwrap()
}

fn fail_inserts(conn: &Connection, table: &str) {
    conn.execute_batch(&format!(
        "CREATE TRIGGER fail BEFORE INSERT ON {table} BEGIN SELECT RAISE(ABORT, 'injected'); END"
    ))
    .unwrap();
}

fn allow_inserts(conn: &Connection) {
    conn.execute_batch("DROP TRIGGER fail").unwrap();
}

fn failed_logs_store(dir: &Path, records: &[LogRecord]) -> SqliteStore {
    let mut store = SqliteStore::open(dir).unwrap();
    store.ensure_open(Signal::Logs, &day(2 * DAY)).unwrap();
    let blocker = day_conn(&store, Signal::Logs, 2 * DAY);
    fail_inserts(&blocker, "logs");
    assert!(store.append(records).is_err());
    assert_eq!(count(&day_conn(&store, Signal::Logs, 0), "logs"), 3);
    assert_eq!(count(&blocker, "logs"), 0);
    allow_inserts(&blocker);
    store
}

#[test]
fn a_retried_multi_day_batch_stores_each_log_once() {
    let dir = temp_dir("write_retry_logs");
    let records = two_day_logs();
    let mut store = failed_logs_store(&dir, &records);

    store.append(&records).unwrap();
    assert_eq!(store.scan(0..3 * DAY).unwrap(), records);

    store.append(&records).unwrap();
    assert_eq!(store.scan(0..3 * DAY).unwrap(), records);
}

#[test]
fn a_retry_after_a_reopen_stores_each_log_once() {
    let dir = temp_dir("write_retry_logs_reopen");
    let records = two_day_logs();
    drop(failed_logs_store(&dir, &records));

    let mut store = SqliteStore::open(&dir).unwrap();
    store.append(&records).unwrap();
    assert_eq!(store.scan(0..3 * DAY).unwrap(), records);
}

#[test]
fn a_retried_multi_day_metrics_batch_stores_each_point_and_series_once() {
    let dir = temp_dir("write_retry_metrics");
    let points = two_day_points();
    let mut store = SqliteStore::open(&dir).unwrap();
    store.ensure_open(Signal::Metrics, &day(2 * DAY)).unwrap();
    let blocker = day_conn(&store, Signal::Metrics, 2 * DAY);
    fail_inserts(&blocker, "points");
    assert!(store.append_metrics(&points).is_err());
    assert_eq!(count(&blocker, "series"), 0);
    allow_inserts(&blocker);

    store.append_metrics(&points).unwrap();
    store.append_metrics(&points).unwrap();
    assert_eq!(store.scan_metrics(0..3 * DAY).unwrap(), points);
    for at in [0, 2 * DAY] {
        let conn = day_conn(&store, Signal::Metrics, at);
        assert_eq!(count(&conn, "series"), 1);
        assert_eq!(count(&conn, "points"), 2);
    }
}

#[test]
fn a_day_file_from_before_the_key_table_is_deduplicated() {
    let dir = temp_dir("write_retry_legacy");
    fs::create_dir_all(dir.join("logs")).unwrap();
    let path = dir.join("logs/1970-01-01.sqlite");
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/sqlite/logs/1970-01-01.sqlite"
        ),
        &path,
    )
    .unwrap();
    let before = count(&Connection::open(&path).unwrap(), "logs");

    let mut store = SqliteStore::open(&dir).unwrap();
    store.append(&[log(10)]).unwrap();
    store.append(&[log(10)]).unwrap();
    assert_eq!(
        count(&day_conn(&store, Signal::Logs, 0), "logs"),
        before + 1
    );
}

fn stored_logs(name: &str, batches: &[Vec<LogRecord>]) -> i64 {
    let dir = temp_dir(name);
    let mut store = SqliteStore::open(&dir).unwrap();
    for batch in batches {
        store.append(batch).unwrap();
    }
    count(&day_conn(&store, Signal::Logs, 0), "logs")
}

#[test]
fn batches_differing_by_a_null_or_an_empty_body_are_both_stored() {
    let absent = LogRecord {
        body: None,
        ..log(10)
    };
    let empty = LogRecord {
        body: Some(AnyValue::Empty),
        ..log(10)
    };
    assert_eq!(
        stored_logs("write_key_null", &[vec![absent], vec![empty]]),
        2
    );
}

#[test]
fn batches_differing_by_where_text_splits_are_both_stored() {
    let joined = LogRecord {
        scope_name: "ab".into(),
        scope_version: "".into(),
        ..log(10)
    };
    let split = LogRecord {
        scope_name: "a".into(),
        scope_version: "b".into(),
        ..log(10)
    };
    assert_eq!(
        stored_logs("write_key_text", &[vec![joined], vec![split]]),
        2
    );
}

#[test]
fn many_distinct_batches_are_all_stored() {
    let batches: Vec<_> = (0..300).map(|time| vec![log(time)]).collect();
    assert_eq!(stored_logs("write_key_many", &batches), 300);
}
