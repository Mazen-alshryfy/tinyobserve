use crate::{AnyValue, Cursor, KeyValue, Span, query::has};

/// Traces per page when the caller gives no limit.
pub const DEFAULT_TRACE_LIMIT: usize = 20;
/// Most traces per page; larger limits are capped.
pub const MAX_TRACE_LIMIT: usize = 100;

/// Filters for a trace search; a trace matches when one span meets every filter that is set.
#[derive(Debug, Clone, PartialEq)]
pub struct TraceQuery {
    /// Inclusive.
    pub start_unix_nano: u64,
    /// Exclusive.
    pub end_unix_nano: u64,
    /// Required `service.name` of the span resource.
    pub service: Option<String>,
    /// Required span name.
    pub operation: Option<String>,
    /// Shortest span duration in nanoseconds.
    pub min_duration_nanos: Option<u64>,
    /// Pairs that must each equal an attribute of the same span.
    pub attributes: Vec<(String, AnyValue)>,
    /// Only traces whose summary reports an error.
    pub errors_only: bool,
}

impl TraceQuery {
    /// One span must meet every set condition. `errors_only` is not part of it.
    #[must_use]
    pub fn matches_span(
        &self,
        start: u64,
        end: u64,
        name: &str,
        resource: &[KeyValue],
        attributes: &[KeyValue],
    ) -> bool {
        (self.start_unix_nano..self.end_unix_nano).contains(&start)
            && self.service.as_ref().is_none_or(|service| {
                has(resource, "service.name", &AnyValue::String(service.clone()))
            })
            && self
                .operation
                .as_ref()
                .is_none_or(|operation| operation == name)
            && self
                .min_duration_nanos
                .is_none_or(|min| end.saturating_sub(start) >= min)
            && self.attributes.iter().all(|(k, v)| has(attributes, k, v))
    }
}

/// The root span of a trace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceRoot {
    /// `service.name` of the root span resource, if set.
    pub service: Option<String>,
    /// Root span name.
    pub name: String,
}

/// Exact summary of one trace over all its spans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceSummary {
    /// Id of the trace.
    pub trace_id: Vec<u8>,
    /// Earliest span start in Unix nanoseconds.
    pub start_unix_nano: u64,
    /// Nanoseconds from the earliest span start to the latest span end.
    pub duration_nanos: u64,
    /// Number of spans of the trace.
    pub span_count: u64,
    /// Whether any span has an error status.
    pub error: bool,
    /// The root span, if the trace has one.
    pub root: Option<TraceRoot>,
    /// No root, or a span whose parent is not in the trace.
    pub incomplete: bool,
}

/// `traces` may hold fewer than the limit while `next` is `Some`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TracePage {
    /// Traces of this page, newest first.
    pub traces: Vec<TraceSummary>,
    /// Position of each trace in `traces`, same order and length. A search resumes strictly
    /// after a cursor.
    pub cursors: Vec<Cursor>,
    /// Where to resume the search.
    pub next: Option<Cursor>,
}

/// A trace with its summary and its stored spans.
#[derive(Debug, Clone, PartialEq)]
pub struct Trace {
    /// Summary over every span, including any not in `spans`.
    pub summary: TraceSummary,
    /// Earliest spans first; fewer than `summary.span_count` when truncated.
    pub spans: Vec<Span>,
}

impl Trace {
    /// Whether `spans` holds fewer spans than the summary counts.
    #[must_use]
    pub fn truncated(&self) -> bool {
        (self.spans.len() as u64) < self.summary.span_count
    }

    /// Whether the trace has no root, has an orphaned span, or is truncated.
    #[must_use]
    pub fn incomplete(&self) -> bool {
        self.summary.incomplete || self.truncated()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn resource(service: AnyValue) -> Vec<KeyValue> {
        vec![KeyValue {
            key: "service.name".into(),
            value: Some(service),
        }]
    }

    fn query() -> TraceQuery {
        TraceQuery {
            start_unix_nano: 100,
            end_unix_nano: 200,
            service: None,
            operation: None,
            min_duration_nanos: None,
            attributes: Vec::new(),
            errors_only: false,
        }
    }

    fn attrs(pairs: &[(&str, AnyValue)]) -> Vec<KeyValue> {
        pairs
            .iter()
            .map(|(key, value)| KeyValue {
                key: (*key).into(),
                value: Some(value.clone()),
            })
            .collect()
    }

    fn summary(span_count: u64, incomplete: bool) -> TraceSummary {
        TraceSummary {
            trace_id: vec![1; 16],
            start_unix_nano: 0,
            duration_nanos: 0,
            span_count,
            error: false,
            root: None,
            incomplete,
        }
    }

    fn span() -> Span {
        Span {
            trace_id: vec![1; 16],
            span_id: vec![2; 8],
            parent_span_id: vec![],
            trace_state: String::new(),
            flags: 0,
            name: "op".into(),
            kind: 0,
            start_time_unix_nano: 0,
            end_time_unix_nano: 0,
            attributes: vec![],
            events: vec![],
            links: vec![],
            status_code: 0,
            status_message: String::new(),
            resource_attributes: Arc::from(vec![]),
            scope_name: "".into(),
            scope_version: "".into(),
        }
    }

    #[test]
    fn range_is_start_inclusive_end_exclusive() {
        let q = query();
        assert!(!q.matches_span(99, 99, "op", &[], &[]));
        assert!(q.matches_span(100, 100, "op", &[], &[]));
        assert!(q.matches_span(199, 199, "op", &[], &[]));
        assert!(!q.matches_span(200, 200, "op", &[], &[]));
    }

    #[test]
    fn service_alone() {
        let q = TraceQuery {
            service: Some("api".into()),
            ..query()
        };
        assert!(q.matches_span(
            150,
            160,
            "op",
            &resource(AnyValue::String("api".into())),
            &[]
        ));
        assert!(!q.matches_span(
            150,
            160,
            "op",
            &resource(AnyValue::String("web".into())),
            &[]
        ));
        assert!(!q.matches_span(150, 160, "op", &[], &[]));
    }

    #[test]
    fn non_string_service_name_does_not_match() {
        let q = TraceQuery {
            service: Some("1".into()),
            ..query()
        };
        assert!(!q.matches_span(150, 160, "op", &resource(AnyValue::Int(1)), &[]));
    }

    #[test]
    fn operation_alone() {
        let q = TraceQuery {
            operation: Some("op".into()),
            ..query()
        };
        assert!(q.matches_span(150, 160, "op", &[], &[]));
        assert!(!q.matches_span(150, 160, "other", &[], &[]));
    }

    #[test]
    fn min_duration_alone() {
        let q = TraceQuery {
            min_duration_nanos: Some(10),
            ..query()
        };
        assert!(q.matches_span(150, 160, "op", &[], &[]));
        assert!(!q.matches_span(150, 159, "op", &[], &[]));
    }

    #[test]
    fn end_before_start_has_zero_duration() {
        let q = TraceQuery {
            min_duration_nanos: Some(1),
            ..query()
        };
        assert!(!q.matches_span(150, 100, "op", &[], &[]));
        let q = TraceQuery {
            min_duration_nanos: Some(0),
            ..query()
        };
        assert!(q.matches_span(150, 100, "op", &[], &[]));
    }

    #[test]
    fn every_set_condition_is_needed() {
        let q = TraceQuery {
            service: Some("api".into()),
            operation: Some("op".into()),
            min_duration_nanos: Some(10),
            attributes: vec![("x".into(), AnyValue::String("1".into()))],
            ..query()
        };
        let api = resource(AnyValue::String("api".into()));
        let x = attrs(&[("x", AnyValue::String("1".into()))]);
        assert!(q.matches_span(150, 160, "op", &api, &x));
        assert!(!q.matches_span(50, 160, "op", &api, &x));
        assert!(!q.matches_span(150, 160, "op", &[], &x));
        assert!(!q.matches_span(150, 160, "other", &api, &x));
        assert!(!q.matches_span(150, 155, "op", &api, &x));
        assert!(!q.matches_span(150, 160, "op", &api, &[]));
    }

    #[test]
    fn attribute_alone() {
        let q = TraceQuery {
            attributes: vec![("x".into(), AnyValue::String("1".into()))],
            ..query()
        };
        let hit = attrs(&[("y", AnyValue::Int(2)), ("x", AnyValue::String("1".into()))]);
        assert!(q.matches_span(150, 160, "op", &[], &hit));
        assert!(!q.matches_span(
            150,
            160,
            "op",
            &[],
            &attrs(&[("x", AnyValue::String("2".into()))])
        ));
        assert!(!q.matches_span(
            150,
            160,
            "op",
            &[],
            &attrs(&[("y", AnyValue::String("1".into()))])
        ));
        assert!(!q.matches_span(150, 160, "op", &[], &[]));
    }

    #[test]
    fn attribute_type_must_match() {
        let q = TraceQuery {
            attributes: vec![("code".into(), AnyValue::Int(500))],
            ..query()
        };
        assert!(q.matches_span(150, 160, "op", &[], &attrs(&[("code", AnyValue::Int(500))])));
        assert!(!q.matches_span(
            150,
            160,
            "op",
            &[],
            &attrs(&[("code", AnyValue::String("500".into()))])
        ));
    }

    #[test]
    fn errors_only_does_not_affect_span_match() {
        let q = TraceQuery {
            errors_only: true,
            ..query()
        };
        assert!(q.matches_span(150, 160, "op", &[], &[]));
    }

    #[test]
    fn truncated_and_incomplete() {
        let whole = Trace {
            summary: summary(1, false),
            spans: vec![span()],
        };
        assert!(!whole.truncated());
        assert!(!whole.incomplete());

        let cut = Trace {
            summary: summary(2, false),
            spans: vec![span()],
        };
        assert!(cut.truncated());
        assert!(cut.incomplete());

        let orphan = Trace {
            summary: summary(1, true),
            spans: vec![span()],
        };
        assert!(!orphan.truncated());
        assert!(orphan.incomplete());
    }
}
