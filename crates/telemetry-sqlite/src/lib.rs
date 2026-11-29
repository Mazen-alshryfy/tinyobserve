use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use prost::Message;
use rusqlite::{Connection, OpenFlags, params};
use serde::Deserialize;
use tokio::sync::{mpsc, oneshot};

use tinyobserve_telemetry::{
    self as telemetry, AnyValue, Cursor, KeyValue, LogRecord, Page, Query, QueryError, Signal,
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
}

const NANOS_PER_DAY: u64 = 86_400_000_000_000;
const MAX_CACHED_FILES: usize = 4;
// Must stay at least the ingest in-flight limit, or accepted requests could be refused here.
const QUEUE_DEPTH: usize = 4;
// Bounds how long an abandoned search can hold the reader thread, so it must stay
// at or below the API search timeout minimum of 1s.
const SEARCH_BUSY_TIMEOUT: Duration = Duration::from_secs(1);
// Must stay at least the API in-flight limit, or accepted searches could be refused here.
const READ_QUEUE_DEPTH: usize = 4;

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

type Job = (Vec<LogRecord>, oneshot::Sender<Result<(), String>>);

type ReadJob = (
    Query,
    usize,
    Option<Cursor>,
    oneshot::Sender<Result<Page, String>>,
);

#[derive(Clone)]
pub struct SqliteLogStore {
    jobs: mpsc::Sender<Job>,
    reads: mpsc::Sender<ReadJob>,
}

impl SqliteLogStore {
    pub fn start(data_dir: &Path) -> Result<Self, Error> {
        let mut store = SqliteStore::open(data_dir)?;
        let reader = SqliteStore::open(data_dir)?;
        let (reads, mut read_queue) = mpsc::channel::<ReadJob>(READ_QUEUE_DEPTH);
        thread::spawn(move || {
            while let Some((query, limit, after, reply)) = read_queue.blocking_recv() {
                let result = reader
                    .search(&query, limit, after, DEFAULT_BUDGET, || reply.is_closed())
                    .map_err(|err| err.to_string());
                let _ = reply.send(result);
            }
        });
        let (jobs, mut queue) = mpsc::channel::<Job>(QUEUE_DEPTH);
        thread::spawn(move || {
            while let Some((records, reply)) = queue.blocking_recv() {
                let result = store.append(&records).map_err(|err| err.to_string());
                if let Err(err) = &result {
                    eprintln!("write failed: {err}");
                }
                let _ = reply.send(result);
            }
        });
        Ok(Self { jobs, reads })
    }
}

impl telemetry::LogStore for SqliteLogStore {
    async fn append(&self, records: Vec<LogRecord>) -> Result<(), telemetry::Error> {
        let (reply, committed) = oneshot::channel();
        self.jobs
            .try_send((records, reply))
            .map_err(|_| telemetry::Error::StorageUnavailable)?;
        match committed.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(message)) => Err(telemetry::Error::WriteFailed(message)),
            Err(_) => Err(telemetry::Error::WriteFailed("writer stopped".into())),
        }
    }

    async fn scan(
        &self,
        query: Query,
        limit: usize,
        after: Option<Cursor>,
    ) -> Result<Page, QueryError> {
        let (reply, page) = oneshot::channel();
        self.reads
            .try_send((query, limit, after, reply))
            .map_err(|_| QueryError::StorageUnavailable)?;
        match page.await {
            Ok(Ok(page)) => Ok(page),
            Ok(Err(message)) => Err(QueryError::ReadFailed(message)),
            Err(_) => Err(QueryError::ReadFailed("reader stopped".into())),
        }
    }
}

pub struct SqliteStore {
    dir: PathBuf,
    // ponytail: bounded by clearing the whole cache past MAX_CACHED_FILES, use an LRU if reopen cost shows up
    connections: HashMap<String, Connection>,
}

impl SqliteStore {
    pub fn open(data_dir: &Path) -> Result<Self, Error> {
        let dir = data_dir.join(Signal::Logs.as_str());
        fs::create_dir_all(&dir)?;
        Ok(Self {
            dir,
            connections: HashMap::new(),
        })
    }

    fn path(&self, day: &str) -> PathBuf {
        self.dir.join(format!("{day}.sqlite"))
    }

    fn ensure_open(&mut self, day: &str) -> Result<(), Error> {
        if self.connections.contains_key(day) {
            return Ok(());
        }
        let conn = Connection::open(self.path(day))?;
        conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get::<_, String>(0))?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.execute_batch(SCHEMA)?;
        self.connections.insert(day.to_owned(), conn);
        Ok(())
    }

    fn append(&mut self, records: &[LogRecord]) -> Result<(), Error> {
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
            self.ensure_open(day)?;
        }

        let mut last_resource: Option<(Arc<[KeyValue]>, Vec<u8>)> = None;
        // ponytail: commits across day files aren't atomic; a failure after the first commit makes a retry duplicate earlier days
        for (day, records) in &by_day {
            let Some(conn) = self.connections.get_mut(day) else {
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

    /// Records with `time_unix_nano` in `range`, ascending by time.
    pub fn scan(&self, range: Range<u64>) -> Result<Vec<LogRecord>, Error> {
        if range.start >= range.end {
            return Ok(Vec::new());
        }
        let start = i64::try_from(range.start).unwrap_or(i64::MAX);
        let end = i64::try_from(range.end).unwrap_or(i64::MAX);
        let mut out = Vec::new();
        for day_index in range.start / NANOS_PER_DAY..=(range.end - 1) / NANOS_PER_DAY {
            let path = self.path(&day_name(day_index));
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
            let path = self.path(&day_name(day_index));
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
        let store = SqliteLogStore { jobs, reads };
        let resource = attrs("svc");
        let result = block_on(telemetry::LogStore::append(
            &store,
            vec![record(1, &resource)],
        ));
        assert!(matches!(result, Err(telemetry::Error::StorageUnavailable)));
    }

    fn scan_all(store: &SqliteLogStore) -> Result<Page, QueryError> {
        block_on(telemetry::LogStore::scan(store, query(0, 100), 10, None))
    }

    #[test]
    fn dead_reader_is_unavailable() {
        let (jobs, _) = mpsc::channel(1);
        let (reads, queue) = mpsc::channel(1);
        drop(queue);
        let store = SqliteLogStore { jobs, reads };
        assert!(matches!(
            scan_all(&store),
            Err(QueryError::StorageUnavailable)
        ));
    }

    #[test]
    fn full_reader_queue_is_unavailable() {
        let (jobs, _) = mpsc::channel(1);
        let (reads, _queue) = mpsc::channel(1);
        let (reply, _) = oneshot::channel();
        reads.try_send((query(0, 100), 1, None, reply)).unwrap();
        let store = SqliteLogStore { jobs, reads };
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
        assert!(matches!(result, Err(telemetry::Error::WriteFailed(_))));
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
}
