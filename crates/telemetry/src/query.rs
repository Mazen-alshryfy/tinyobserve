use crate::{
    AnyValue, DEFAULT_TRACE_LIMIT, KeyValue, LogRecord, LogStore, MAX_STEPS, MAX_TRACE_LIMIT,
    MetricQuery, MetricResult, MetricStore, Trace, TracePage, TraceQuery, TraceStore,
    metrics::first_value,
};

/// Filters for a log search; every filter that is set must match.
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    /// Inclusive.
    pub start_unix_nano: u64,
    /// Exclusive.
    pub end_unix_nano: u64,
    /// Required `service.name` resource attribute.
    pub service: Option<String>,
    /// Lowest severity number accepted; records without a severity (0) never match.
    pub min_severity_number: Option<i32>,
    /// Pairs that must equal a record attribute or a resource attribute.
    pub attributes: Vec<(String, AnyValue)>,
    /// Case-insensitive substring the string body must contain.
    pub text: Option<String>,
}

/// Named severity level of a log record, as accepted in search filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// OTLP severity numbers 1 to 4.
    Trace,
    /// OTLP severity numbers 5 to 8.
    Debug,
    /// OTLP severity numbers 9 to 12.
    Info,
    /// OTLP severity numbers 13 to 16.
    Warn,
    /// OTLP severity numbers 17 to 20.
    Error,
    /// OTLP severity numbers 21 to 24.
    Fatal,
}

impl Severity {
    /// Lowest OTLP severity number of the level.
    #[must_use]
    pub fn number(self) -> i32 {
        match self {
            Self::Trace => 1,
            Self::Debug => 5,
            Self::Info => 9,
            Self::Warn => 13,
            Self::Error => 17,
            Self::Fatal => 21,
        }
    }
}

/// Position of a record in a search, used to resume right after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    /// Time of the record in Unix nanoseconds.
    pub time_unix_nano: u64,
    /// Store-assigned order among records with the same time.
    pub sequence: u64,
}

/// `records` may hold fewer than the limit while `next` is `Some`.
/// `None` means nothing older matches in the range.
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    /// Records of this page, newest first.
    pub records: Vec<LogRecord>,
    /// Position of each record in `records`, same order and length. A search resumes strictly
    /// after a cursor.
    pub cursors: Vec<Cursor>,
    /// Where to resume the search.
    pub next: Option<Cursor>,
}

/// Why a read failed.
#[derive(Debug, thiserror::Error)]
pub enum QueryError {
    /// The query is malformed or exceeds a limit; the message says which.
    #[error("invalid query: {0}")]
    InvalidQuery(&'static str),
    /// The store cannot be reached.
    #[error("storage is not available")]
    StorageUnavailable,
    /// The store failed while reading.
    #[error("read failed: {0}")]
    ReadFailed(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The requested item does not exist.
    #[error("{0}")]
    NotFound(&'static str),
    /// The read hit its time limit.
    #[error("storage read timed out")]
    TimedOut,
    /// A summary lacks the requested quantile.
    #[error("summary has no {wanted} quantile, it has {}", quantile_list(.available))]
    MissingQuantile {
        /// The quantile asked for.
        wanted: f64,
        /// Quantiles the summary has, in the order sent.
        available: Vec<f64>,
    },
}

fn quantile_list(quantiles: &[f64]) -> String {
    if quantiles.is_empty() {
        return "none".into();
    }
    quantiles
        .iter()
        .map(f64::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Records per page when the caller gives no limit.
pub const DEFAULT_LIMIT: usize = 100;
/// Most records per page; larger limits are capped.
pub const MAX_LIMIT: usize = 1000;
/// Longest query range, 31 days.
pub const MAX_RANGE_NANOS: u64 = 31 * 86_400_000_000_000;

/// Most metric names one listing returns.
pub const MAX_NAMES: usize = 1000;

/// Kind of a metric as shown in listings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MetricNameKind {
    /// Instantaneous value.
    Gauge,
    // Declared before Counter so the derived order matches the stored (kind, monotonic) order.
    /// Sum that can decrease.
    UpDownCounter,
    /// Sum that only increases.
    Counter,
    /// Distribution of recorded values.
    Histogram,
    /// Summary with client-side quantiles.
    Summary,
}

impl MetricNameKind {
    /// Lowercase name of the kind.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gauge => "gauge",
            Self::Counter => "counter",
            Self::UpDownCounter => "updowncounter",
            Self::Histogram => "histogram",
            Self::Summary => "summary",
        }
    }
}

/// A metric listed with its kind and unit.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct MetricName {
    /// Metric name.
    pub name: String,
    /// Kind of the metric.
    pub kind: MetricNameKind,
    /// Unit of the values.
    pub unit: String,
    /// Distinct Series of this entry over the range.
    pub series: u64,
}

/// Result of listing metric names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetricNames {
    /// Names found, in ascending order.
    pub metrics: Vec<MetricName>,
    /// Whether more than `MAX_NAMES` names matched.
    pub truncated: bool,
}

/// Most values listed per tag.
pub const MAX_TAG_VALUES: usize = 20;

/// Where a tag is attached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TagKind {
    /// Attribute of the resource.
    Resource,
    /// Attribute of the data point.
    Point,
}

impl TagKind {
    /// Lowercase name of the kind.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Resource => "resource",
            Self::Point => "point",
        }
    }
}

/// A value of a tag and the number of Series carrying it.
#[derive(Debug, Clone, PartialEq)]
pub struct TagValue {
    /// The value.
    pub value: AnyValue,
    /// Series of the metric carrying this value.
    pub series: u64,
}

/// A tag key of a metric with its distinct values.
#[derive(Debug, Clone, PartialEq)]
pub struct Tag {
    /// Attribute key.
    pub key: String,
    /// Where the key is attached.
    pub kind: TagKind,
    /// Number of distinct values, listed or not.
    pub value_count: u64,
    /// Most Series first, at most `MAX_TAG_VALUES`.
    pub values: Vec<TagValue>,
}

/// Tags of a metric over a range.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MetricTags {
    /// Distinct Series of the metric in the range.
    pub series: u64,
    /// Tags, most values first.
    pub tags: Vec<Tag>,
}

/// Read entry point: validates each query and clamps limits and ranges before calling the store.
pub struct Search<S> {
    store: S,
}

impl<S> Search<S> {
    /// Reads from `store`.
    pub fn new(store: S) -> Self {
        Self { store }
    }
}

/// Returns `end` clamped so a record stamped `i64::MAX` stays inside the half-open range.
fn checked_range(start: u64, end: u64) -> Result<u64, QueryError> {
    let end = end.min(i64::MAX as u64 + 1);
    if start >= end {
        return Err(QueryError::InvalidQuery("start must be before end"));
    }
    if end - start > MAX_RANGE_NANOS {
        return Err(QueryError::InvalidQuery("range must not exceed 31 days"));
    }
    Ok(end)
}

impl<S: MetricStore> Search<S> {
    /// Rejects an empty name, an invalid range or step, too many steps and repeated `by` keys, then aggregates.
    pub async fn metrics(&self, mut query: MetricQuery) -> Result<MetricResult, QueryError> {
        if query.name.is_empty() {
            return Err(QueryError::InvalidQuery("metric name must not be empty"));
        }
        if query.step_nanos == 0 {
            return Err(QueryError::InvalidQuery("step must be at least 1"));
        }
        query.end_unix_nano = checked_range(query.start_unix_nano, query.end_unix_nano)?;
        if query.steps()? > MAX_STEPS {
            return Err(QueryError::InvalidQuery(
                "too many steps, use a larger step",
            ));
        }
        let by = &query.by;
        if by.iter().enumerate().any(|(i, key)| by[..i].contains(key)) {
            return Err(QueryError::InvalidQuery("by labels must be distinct"));
        }
        self.store.aggregate(query).await
    }

    /// Rejects an empty name or an invalid range, then reads the tags of the metric.
    pub async fn metric_tags(
        &self,
        name: String,
        start: u64,
        end: u64,
    ) -> Result<MetricTags, QueryError> {
        if name.is_empty() {
            return Err(QueryError::InvalidQuery("metric name must not be empty"));
        }
        let end = checked_range(start, end)?;
        self.store.tags(name, start, end).await
    }

    /// Lists metrics with a series in the range, ascending, truncated at `MAX_NAMES`.
    pub async fn metric_names(&self, start: u64, end: u64) -> Result<MetricNames, QueryError> {
        let end = checked_range(start, end)?;
        let mut metrics = self.store.names(start, end, MAX_NAMES + 1).await?;
        let truncated = metrics.len() > MAX_NAMES;
        metrics.truncate(MAX_NAMES);
        Ok(MetricNames { metrics, truncated })
    }
}

impl<S: TraceStore> Search<S> {
    /// Searches traces newest first. `limit` defaults to `DEFAULT_TRACE_LIMIT`, must be at least 1 and is capped at `MAX_TRACE_LIMIT`.
    pub async fn traces(
        &self,
        mut query: TraceQuery,
        limit: Option<usize>,
        after: Option<Cursor>,
    ) -> Result<TracePage, QueryError> {
        let limit = limit.unwrap_or(DEFAULT_TRACE_LIMIT);
        if limit == 0 {
            return Err(QueryError::InvalidQuery("limit must be at least 1"));
        }
        query.end_unix_nano = checked_range(query.start_unix_nano, query.end_unix_nano)?;
        self.store
            .search_traces(query, limit.min(MAX_TRACE_LIMIT), after)
            .await
    }

    /// Fetches one trace. The id must be 16 bytes; an unknown id is `NotFound`.
    pub async fn trace(&self, trace_id: Vec<u8>) -> Result<Trace, QueryError> {
        if trace_id.len() != 16 {
            return Err(QueryError::InvalidQuery("trace_id must be 16 bytes"));
        }
        self.store
            .trace(trace_id)
            .await?
            .ok_or(QueryError::NotFound("trace not found"))
    }
}

impl<S: LogStore> Search<S> {
    /// Searches logs newest first. `limit` defaults to `DEFAULT_LIMIT`, must be at least 1 and is capped at `MAX_LIMIT`.
    pub async fn logs(
        &self,
        mut query: Query,
        limit: Option<usize>,
        after: Option<Cursor>,
    ) -> Result<Page, QueryError> {
        let limit = limit.unwrap_or(DEFAULT_LIMIT);
        if limit == 0 {
            return Err(QueryError::InvalidQuery("limit must be at least 1"));
        }
        query.end_unix_nano = checked_range(query.start_unix_nano, query.end_unix_nano)?;
        self.store.scan(query, limit.min(MAX_LIMIT), after).await
    }

    /// Counts matching logs per group. Rejects an invalid range and repeated `by` keys.
    pub async fn log_counts(&self, mut query: LogCountQuery) -> Result<Vec<LogCount>, QueryError> {
        query.query.end_unix_nano =
            checked_range(query.query.start_unix_nano, query.query.end_unix_nano)?;
        let by = &query.by;
        if by.iter().enumerate().any(|(i, key)| by[..i].contains(key)) {
            return Err(QueryError::InvalidQuery("by labels must be distinct"));
        }
        self.store.count(query).await
    }
}

pub(crate) fn has(attributes: &[KeyValue], key: &str, value: &AnyValue) -> bool {
    attributes
        .iter()
        .any(|kv| kv.key == key && kv.value.as_ref() == Some(value))
}

impl Query {
    /// Whether the record satisfies every filter that is set.
    #[must_use]
    pub fn matches(&self, record: &LogRecord) -> bool {
        (self.start_unix_nano..self.end_unix_nano).contains(&record.time_unix_nano)
            && self
                .min_severity_number
                .is_none_or(|min| record.severity_number != 0 && record.severity_number >= min)
            && self.service.as_ref().is_none_or(|service| {
                has(
                    &record.resource_attributes,
                    "service.name",
                    &AnyValue::String(service.clone()),
                )
            })
            && self.attributes.iter().all(|(key, value)| {
                has(&record.attributes, key, value) || has(&record.resource_attributes, key, value)
            })
            && self.text.as_ref().is_none_or(|text| {
                matches!(&record.body, Some(AnyValue::String(body))
                    if body.to_lowercase().contains(&text.to_lowercase()))
            })
    }
}

/// Log records to count: those matching `query`, grouped by the `by` keys.
#[derive(Debug, Clone, PartialEq)]
pub struct LogCountQuery {
    /// Filters a record must satisfy to be counted.
    pub query: Query,
    /// Keys whose values split the count into groups.
    pub by: Vec<String>,
}

/// Number of matching records sharing the same `by` values.
#[derive(Debug, Clone, PartialEq)]
pub struct LogCount {
    /// One entry per `by` key, `None` when the record has no such attribute.
    pub labels: Vec<(String, Option<AnyValue>)>,
    /// Matching records in the group.
    pub count: u64,
}

/// Most groups a log count may produce.
pub const MAX_LOG_GROUPS: usize = 100;

/// Counts the log records it is given, grouped like a metric aggregation.
pub struct LogCounter {
    query: LogCountQuery,
    groups: Vec<LogCount>,
}

impl LogCounter {
    /// Starts an empty count for `query`.
    #[must_use]
    pub fn new(query: LogCountQuery) -> Self {
        Self {
            query,
            groups: Vec::new(),
        }
    }

    /// Counts the record if it matches. Errors when it would start a group beyond `MAX_LOG_GROUPS`.
    pub fn record(&mut self, record: &LogRecord) -> Result<(), QueryError> {
        if !self.query.query.matches(record) {
            return Ok(());
        }
        let labels: Vec<(&str, Option<&AnyValue>)> = self
            .query
            .by
            .iter()
            .map(|key| {
                (
                    key.as_str(),
                    first_value(key, [&record.attributes, &record.resource_attributes]),
                )
            })
            .collect();
        // ponytail: linear search, fine under the 100-group ceiling
        let same = |g: &LogCount| {
            g.labels
                .iter()
                .zip(&labels)
                .all(|((k, v), (key, value))| k.as_str() == *key && v.as_ref() == *value)
        };
        if let Some(group) = self.groups.iter_mut().find(|g| same(g)) {
            group.count += 1;
            return Ok(());
        }
        if self.groups.len() >= MAX_LOG_GROUPS {
            return Err(QueryError::InvalidQuery(
                "query produces too many groups, add filters or fewer by labels",
            ));
        }
        let labels = labels
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value.cloned()))
            .collect();
        self.groups.push(LogCount { labels, count: 1 });
        Ok(())
    }

    /// The groups in first-seen order.
    #[must_use]
    pub fn finish(self) -> Vec<LogCount> {
        self.groups
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn kv(key: &str, value: AnyValue) -> KeyValue {
        KeyValue {
            key: key.into(),
            value: Some(value),
        }
    }

    fn s(value: &str) -> AnyValue {
        AnyValue::String(value.into())
    }

    fn record() -> LogRecord {
        LogRecord {
            time_unix_nano: 10,
            observed_time_unix_nano: 0,
            severity_number: 9,
            severity_text: String::new(),
            body: Some(s("Disk ÉCHEC")),
            attributes: vec![
                kv("http.status", AnyValue::Int(200)),
                kv("k", s("a")),
                kv("k", s("b")),
            ],
            resource_attributes: Arc::from(vec![
                kv("service.name", s("api")),
                kv("region", s("eu")),
            ]),
            scope_name: "".into(),
            scope_version: "".into(),
            trace_id: Vec::new(),
            span_id: Vec::new(),
            flags: 0,
        }
    }

    fn query() -> Query {
        Query {
            start_unix_nano: 0,
            end_unix_nano: 100,
            service: None,
            min_severity_number: None,
            attributes: Vec::new(),
            text: None,
        }
    }

    #[test]
    fn no_filters_matches() {
        assert!(query().matches(&record()));
    }

    #[test]
    fn time_range_is_start_inclusive_end_exclusive() {
        let q = Query {
            start_unix_nano: 10,
            end_unix_nano: 11,
            ..query()
        };
        assert!(q.matches(&record()));
        let q = Query {
            start_unix_nano: 11,
            end_unix_nano: 20,
            ..query()
        };
        assert!(!q.matches(&record()));
        let q = Query {
            start_unix_nano: 0,
            end_unix_nano: 10,
            ..query()
        };
        assert!(!q.matches(&record()));
    }

    #[test]
    fn service_hit_and_miss() {
        let hit = Query {
            service: Some("api".into()),
            ..query()
        };
        let miss = Query {
            service: Some("db".into()),
            ..query()
        };
        assert!(hit.matches(&record()));
        assert!(!miss.matches(&record()));
    }

    #[test]
    fn service_non_string_does_not_match() {
        let mut r = record();
        r.resource_attributes = Arc::from(vec![kv("service.name", AnyValue::Int(1))]);
        let q = Query {
            service: Some("1".into()),
            ..query()
        };
        assert!(!q.matches(&r));
    }

    #[test]
    fn severity_threshold() {
        let at = Query {
            min_severity_number: Some(9),
            ..query()
        };
        let above = Query {
            min_severity_number: Some(10),
            ..query()
        };
        assert!(at.matches(&record()));
        assert!(!above.matches(&record()));
    }

    #[test]
    fn severity_zero_is_excluded_when_a_min_is_set() {
        let mut r = record();
        r.severity_number = 0;
        let q = Query {
            min_severity_number: Some(0),
            ..query()
        };
        assert!(!q.matches(&r));
        assert!(query().matches(&r));
    }

    fn attr(key: &str, value: AnyValue) -> Query {
        Query {
            attributes: vec![(key.into(), value)],
            ..query()
        }
    }

    #[test]
    fn attribute_on_record() {
        assert!(attr("http.status", AnyValue::Int(200)).matches(&record()));
    }

    #[test]
    fn attribute_on_resource() {
        assert!(attr("region", s("eu")).matches(&record()));
    }

    #[test]
    fn attribute_type_mismatch() {
        assert!(!attr("http.status", s("200")).matches(&record()));
    }

    #[test]
    fn attribute_absent() {
        assert!(!attr("missing", s("x")).matches(&record()));
        assert!(!attr("region", s("us")).matches(&record()));
    }

    #[test]
    fn attribute_duplicate_key_any_occurrence() {
        assert!(attr("k", s("b")).matches(&record()));
    }

    #[test]
    fn text_is_case_insensitive_and_unicode() {
        let q = Query {
            text: Some("échec".into()),
            ..query()
        };
        assert!(q.matches(&record()));
        let q = Query {
            text: Some("DISK".into()),
            ..query()
        };
        assert!(q.matches(&record()));
    }

    #[test]
    fn text_needs_a_string_body() {
        let mut r = record();
        r.body = Some(AnyValue::Int(1));
        let q = Query {
            text: Some("1".into()),
            ..query()
        };
        assert!(!q.matches(&r));
        r.body = None;
        assert!(!q.matches(&r));
    }

    #[test]
    fn empty_text_matches_string_body() {
        let q = Query {
            text: Some(String::new()),
            ..query()
        };
        assert!(q.matches(&record()));
    }

    #[test]
    fn filters_are_anded() {
        let q = Query {
            service: Some("api".into()),
            min_severity_number: Some(9),
            attributes: vec![("region".into(), s("eu"))],
            text: Some("disk".into()),
            ..query()
        };
        assert!(q.matches(&record()));
        let q = Query {
            text: Some("nope".into()),
            ..q
        };
        assert!(!q.matches(&record()));
    }

    fn count(by: &[&str], q: Query, records: &[LogRecord]) -> Result<Vec<LogCount>, QueryError> {
        let mut counter = LogCounter::new(LogCountQuery {
            query: q,
            by: by.iter().map(|k| (*k).to_owned()).collect(),
        });
        for r in records {
            counter.record(r)?;
        }
        Ok(counter.finish())
    }

    fn service(name: &str) -> LogRecord {
        let mut r = record();
        r.resource_attributes = Arc::from(vec![kv("service.name", s(name))]);
        r
    }

    fn group(key: &str, value: Option<AnyValue>, count: u64) -> LogCount {
        LogCount {
            labels: vec![(key.into(), value)],
            count,
        }
    }

    #[test]
    fn counts_per_resource_attribute() {
        let records = [service("api"), service("db"), service("api")];
        assert_eq!(
            count(&["service.name"], query(), &records).unwrap(),
            vec![
                group("service.name", Some(s("api")), 2),
                group("service.name", Some(s("db")), 1),
            ]
        );
    }

    #[test]
    fn record_attribute_wins_over_resource_attribute() {
        let mut r = service("api");
        r.attributes = vec![kv("service.name", s("override"))];
        assert_eq!(
            count(&["service.name"], query(), &[r]).unwrap(),
            vec![group("service.name", Some(s("override")), 1)]
        );
    }

    #[test]
    fn missing_label_is_its_own_group() {
        let records = [service("api"), record()];
        assert_eq!(
            count(&["host"], query(), &records).unwrap(),
            vec![group("host", None, 2)]
        );
        assert_eq!(
            count(&["region"], query(), &[record(), service("api")]).unwrap(),
            vec![group("region", Some(s("eu")), 1), group("region", None, 1)]
        );
    }

    #[test]
    fn filters_decide_what_is_counted() {
        let mut low = service("api");
        low.severity_number = 5;
        let mut unset = service("api");
        unset.severity_number = 0;
        let mut other = service("db");
        other.attributes = vec![kv("k", s("z"))];
        let records = [service("api"), low, unset, other];
        let total = |q: Query| {
            count(&[], q, &records)
                .unwrap()
                .first()
                .map_or(0, |g| g.count)
        };

        assert_eq!(total(query()), 4);
        assert_eq!(
            total(Query {
                service: Some("api".into()),
                ..query()
            }),
            3
        );
        assert_eq!(
            total(Query {
                min_severity_number: Some(9),
                ..query()
            }),
            2
        );
        assert_eq!(
            total(Query {
                text: Some("DISK".into()),
                ..query()
            }),
            4
        );
        assert_eq!(total(attr("k", s("z"))), 1);
    }

    #[test]
    fn the_101st_group_is_refused() {
        let records: Vec<_> = (0..=MAX_LOG_GROUPS)
            .map(|i| service(&i.to_string()))
            .collect();
        assert_eq!(
            count(&["service.name"], query(), &records[..MAX_LOG_GROUPS])
                .unwrap()
                .len(),
            MAX_LOG_GROUPS
        );
        assert!(matches!(
            count(&["service.name"], query(), &records),
            Err(QueryError::InvalidQuery(_))
        ));
    }

    #[test]
    fn no_records_gives_no_groups() {
        assert!(count(&["service.name"], query(), &[]).unwrap().is_empty());
        assert!(count(&[], query(), &[]).unwrap().is_empty());
    }

    #[test]
    fn ungrouped_is_one_total_only_when_something_matched() {
        let records = [service("api"), service("db")];
        assert_eq!(
            count(&[], query(), &records).unwrap(),
            vec![LogCount {
                labels: Vec::new(),
                count: 2
            }]
        );
        let none = Query {
            service: Some("nope".into()),
            ..query()
        };
        assert!(count(&[], none, &records).unwrap().is_empty());
    }
}
