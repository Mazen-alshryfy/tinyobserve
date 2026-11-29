use std::ops::Range;
use std::sync::Arc;

use crate::otlp::{AnyValue, KeyValue};

pub mod sqlite;

pub type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, Clone, PartialEq)]
pub struct LogRecord {
    pub time_unix_nano: u64,
    pub observed_time_unix_nano: u64,
    pub severity_number: i32,
    pub severity_text: String,
    pub body: Option<AnyValue>,
    pub attributes: Vec<KeyValue>,
    pub resource_attributes: Arc<[KeyValue]>,
    pub scope_name: String,
    pub scope_version: String,
    pub trace_id: Vec<u8>,
    pub span_id: Vec<u8>,
    pub flags: u32,
}

pub trait LogStore {
    /// Returns only after the records are committed.
    fn append(&mut self, records: &[LogRecord]) -> Result<(), Error>;

    /// Records with `time_unix_nano` in `range`, ascending by time.
    fn scan(&self, range: Range<u64>) -> Result<Vec<LogRecord>, Error>;
}
