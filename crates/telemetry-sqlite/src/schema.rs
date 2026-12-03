// Rows are only appended and files never vacuumed, so rowids stay stable
// and search cursors rely on it.
pub(crate) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS logs(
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
pub(crate) const METRICS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS series(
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
pub(crate) const TRACES_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS spans(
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

pub(crate) const SPAN_COLUMNS: &str =
    "trace_id, span_id, parent_span_id, trace_state, flags, name, kind,
    start_time, end_time, status_code, status_message, scope_name, scope_version,
    attributes, resource_attributes, events, links";

// Stored bytes of one span row, as a SQL expression.
pub(crate) const SPAN_SIZE: &str = "length(trace_id) + length(span_id) + length(parent_span_id)
    + length(CAST(trace_state AS BLOB)) + length(CAST(name AS BLOB))
    + length(CAST(status_message AS BLOB)) + length(CAST(scope_name AS BLOB))
    + length(CAST(scope_version AS BLOB)) + length(attributes) + length(resource_attributes)
    + length(events) + length(links)";

pub(crate) const IS_ROOT: &str =
    "(length(parent_span_id) = 0 OR parent_span_id = zeroblob(length(parent_span_id)))";

// Content keys of the batches already committed to a day file, so a retry skips them.
pub(crate) const BATCHES_SCHEMA: &str =
    "CREATE TABLE IF NOT EXISTS batches(key INTEGER PRIMARY KEY) STRICT;";

pub(crate) const KIND_GAUGE: i64 = 1;
pub(crate) const KIND_SUM: i64 = 2;
pub(crate) const KIND_HISTOGRAM: i64 = 3;
pub(crate) const KIND_SUMMARY: i64 = 4;
