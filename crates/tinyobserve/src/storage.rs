use std::ops::Range;
use tinyobserve_telemetry::LogRecord;

pub mod sqlite;

pub type Error = Box<dyn std::error::Error + Send + Sync>;

pub trait LogStore {
    /// Returns only after the records are committed.
    fn append(&mut self, records: &[LogRecord]) -> Result<(), Error>;

    /// Records with `time_unix_nano` in `range`, ascending by time.
    fn scan(&self, range: Range<u64>) -> Result<Vec<LogRecord>, Error>;
}
