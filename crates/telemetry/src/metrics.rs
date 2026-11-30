use std::collections::HashMap;
use std::ops::Range;

use serde::Deserialize;

use crate::query::has;
use crate::{AnyValue, KeyValue, Number, PointValue, QueryError, Temporality};

pub const MAX_STEPS: u64 = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Aggregation {
    Sum,
    Avg,
    Min,
    Max,
    Last,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricKind {
    Gauge,
    Sum {
        monotonic: bool,
        temporality: Temporality,
    },
    Histogram {
        temporality: Temporality,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct MetricQuery {
    pub name: String,
    /// Inclusive.
    pub start_unix_nano: u64,
    /// Exclusive.
    pub end_unix_nano: u64,
    pub step_nanos: u64,
    pub attributes: Vec<(String, AnyValue)>,
    pub by: Vec<String>,
    pub aggregation: Aggregation,
}

impl MetricQuery {
    pub fn steps(&self) -> Result<u64, QueryError> {
        if self.step_nanos == 0 {
            return Err(QueryError::InvalidQuery("step must be at least 1"));
        }
        let range = self
            .end_unix_nano
            .checked_sub(self.start_unix_nano)
            .filter(|range| *range > 0)
            .ok_or(QueryError::InvalidQuery("start must be before end"))?;
        Ok(range / self.step_nanos + u64::from(range % self.step_nanos != 0))
    }

    /// The last step is cut at the end of the range.
    pub fn step_bounds(&self, index: u64) -> Range<u64> {
        let start = index
            .saturating_mul(self.step_nanos)
            .saturating_add(self.start_unix_nano);
        let end = start
            .saturating_add(self.step_nanos)
            .min(self.end_unix_nano)
            .max(start.saturating_add(1));
        start..end
    }

    pub fn matches(&self, resource_attributes: &[KeyValue], attributes: &[KeyValue]) -> bool {
        self.attributes
            .iter()
            .all(|(key, value)| has(attributes, key, value) || has(resource_attributes, key, value))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetricLimits {
    pub series: usize,
    pub groups: usize,
    pub bytes: usize,
}

pub const DEFAULT_METRIC_LIMITS: MetricLimits = MetricLimits {
    series: 10_000,
    groups: 100,
    bytes: 16 << 20,
};

#[derive(Debug, Clone, PartialEq)]
pub struct MetricGroup {
    pub labels: Vec<(String, Option<AnyValue>)>,
    pub values: Vec<Option<f64>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MetricResult {
    pub timestamps_unix_nano: Vec<u64>,
    pub groups: Vec<MetricGroup>,
}

const SERIES_BYTES: usize = 96;
const GROUP_BYTES: usize = 64;
const CELL_BYTES: usize = 24;
const NODE_BYTES: usize = 32;
const TOO_MUCH_MEMORY: &str = "query needs too much memory, narrow the range or the filters";

#[derive(Clone, Copy, Default)]
struct Cell {
    value: f64,
    count: u64,
}

impl Cell {
    fn add(&mut self, aggregation: Aggregation, v: f64) {
        self.value = match (aggregation, self.count) {
            (Aggregation::Min, 1..) => self.value.min(v),
            (Aggregation::Max, 1..) => self.value.max(v),
            (Aggregation::Sum | Aggregation::Avg | Aggregation::Last, 1..) => self.value + v,
            _ => v,
        };
        self.count = self.count.saturating_add(1);
    }

    fn read(&self, aggregation: Aggregation) -> Option<f64> {
        if self.count == 0 {
            return None;
        }
        let v = match aggregation {
            Aggregation::Avg => self.value / self.count as f64,
            _ => self.value,
        };
        v.is_finite().then_some(v)
    }
}

struct SeriesState {
    group: usize,
    last_time: Option<u64>,
    pending: Option<(usize, f64)>,
}

struct GroupState {
    labels: Vec<(String, Option<AnyValue>)>,
    cells: Vec<Cell>,
}

pub struct Aggregator {
    query: MetricQuery,
    limits: MetricLimits,
    steps: usize,
    used: usize,
    series: HashMap<u64, SeriesState>,
    groups: Vec<GroupState>,
}

fn size_of_value(value: &AnyValue) -> usize {
    NODE_BYTES
        + match value {
            AnyValue::String(s) => s.len(),
            AnyValue::Bytes(b) => b.len(),
            AnyValue::Array(items) => items.iter().map(size_of_value).sum(),
            AnyValue::KeyValueList(items) => items
                .iter()
                .map(|kv| kv.key.len() + kv.value.as_ref().map_or(0, size_of_value))
                .sum(),
            _ => 0,
        }
}

fn labels_size(labels: &[(String, Option<AnyValue>)]) -> usize {
    labels
        .iter()
        .map(|(key, value)| NODE_BYTES + key.len() + value.as_ref().map_or(0, size_of_value))
        .sum()
}

fn first_value(key: &str, lists: [&[KeyValue]; 2]) -> Option<AnyValue> {
    lists
        .iter()
        .find_map(|list| list.iter().find(|kv| kv.key == key))
        .and_then(|kv| kv.value.clone())
}

impl Aggregator {
    pub fn new(query: &MetricQuery, limits: MetricLimits) -> Result<Self, QueryError> {
        let steps = query.steps()?;
        if steps > MAX_STEPS {
            return Err(QueryError::InvalidQuery(
                "too many steps, use a larger step",
            ));
        }
        Ok(Self {
            query: query.clone(),
            limits,
            steps: steps as usize,
            used: 0,
            series: HashMap::new(),
            groups: Vec::new(),
        })
    }

    fn charge(&mut self, bytes: usize) -> Result<(), QueryError> {
        self.used = self
            .used
            .checked_add(bytes)
            .filter(|used| *used <= self.limits.bytes)
            .ok_or(QueryError::InvalidQuery(TOO_MUCH_MEMORY))?;
        Ok(())
    }

    /// `false` means the series does not match the filters. A tracked id is kept as is.
    pub fn series(
        &mut self,
        id: u64,
        kind: MetricKind,
        resource_attributes: &[KeyValue],
        attributes: &[KeyValue],
    ) -> Result<bool, QueryError> {
        if self.series.contains_key(&id) {
            return Ok(true);
        }
        if !self.query.matches(resource_attributes, attributes) {
            return Ok(false);
        }
        if matches!(kind, MetricKind::Histogram { .. }) {
            return Err(QueryError::InvalidQuery(
                "histograms support only p50, p95 and p99",
            ));
        }
        if self.series.len() >= self.limits.series {
            return Err(QueryError::InvalidQuery(
                "query matches too many series, add filters",
            ));
        }
        let labels: Vec<_> = self
            .query
            .by
            .iter()
            .map(|key| {
                (
                    key.clone(),
                    first_value(key, [attributes, resource_attributes]),
                )
            })
            .collect();
        let group = match self.groups.iter().position(|g| g.labels == labels) {
            Some(group) => group,
            None => {
                if self.groups.len() >= self.limits.groups {
                    return Err(QueryError::InvalidQuery(
                        "query produces too many groups, add filters or fewer by labels",
                    ));
                }
                let cells = self.steps.saturating_mul(CELL_BYTES);
                self.charge(
                    GROUP_BYTES
                        .saturating_add(labels_size(&labels))
                        .saturating_add(cells),
                )?;
                self.groups.push(GroupState {
                    labels,
                    cells: vec![Cell::default(); self.steps],
                });
                self.groups.len() - 1
            }
        };
        self.charge(SERIES_BYTES)?;
        self.series.insert(
            id,
            SeriesState {
                group,
                last_time: None,
                pending: None,
            },
        );
        Ok(true)
    }

    pub fn tracks(&self, id: u64) -> bool {
        self.series.contains_key(&id)
    }

    /// Value aggregations need no earlier point.
    pub fn baseline_series(&self) -> Vec<u64> {
        Vec::new()
    }

    pub fn point(
        &mut self,
        id: u64,
        _start_time_unix_nano: u64,
        time_unix_nano: u64,
        flags: u32,
        value: PointValue,
    ) -> Result<(), QueryError> {
        let Some(state) = self.series.get_mut(&id) else {
            return Ok(());
        };
        let v = match value {
            PointValue::Gauge(n) | PointValue::Sum { value: n, .. } => match n {
                Number::Int(i) => i as f64,
                Number::Double(d) => d,
            },
            PointValue::Histogram { .. } => return Ok(()),
        };
        let query = &self.query;
        if time_unix_nano < query.start_unix_nano || time_unix_nano >= query.end_unix_nano {
            return Ok(());
        }
        if flags & 1 != 0 || !v.is_finite() || state.last_time.is_some_and(|t| time_unix_nano <= t)
        {
            return Ok(());
        }
        let index = (time_unix_nano - query.start_unix_nano) / query.step_nanos;
        let Ok(index) = usize::try_from(index) else {
            return Ok(());
        };
        let group = &mut self.groups[state.group];
        let Some(cell) = group.cells.get_mut(index) else {
            return Ok(());
        };
        state.last_time = Some(time_unix_nano);
        if query.aggregation == Aggregation::Last {
            if let Some((step, previous)) = state.pending.take_if(|(step, _)| *step != index) {
                group.cells[step].add(Aggregation::Last, previous);
            }
            state.pending = Some((index, v));
        } else {
            cell.add(query.aggregation, v);
        }
        Ok(())
    }

    pub fn finish(mut self) -> MetricResult {
        for state in self.series.values() {
            if let Some((step, v)) = state.pending {
                self.groups[state.group].cells[step].add(Aggregation::Last, v);
            }
        }
        let aggregation = self.query.aggregation;
        let groups = self
            .groups
            .into_iter()
            .map(|g| MetricGroup {
                labels: g.labels,
                values: g.cells.iter().map(|c| c.read(aggregation)).collect(),
            })
            .filter(|g| g.values.iter().any(Option::is_some))
            .collect();
        MetricResult {
            timestamps_unix_nano: (0..self.steps as u64)
                .map(|i| self.query.step_bounds(i).start)
                .collect(),
            groups,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GAUGE: MetricKind = MetricKind::Gauge;
    const COUNTER: MetricKind = MetricKind::Sum {
        monotonic: true,
        temporality: Temporality::Cumulative,
    };

    fn kv(key: &str, value: AnyValue) -> KeyValue {
        KeyValue {
            key: key.into(),
            value: Some(value),
        }
    }

    fn s(value: &str) -> AnyValue {
        AnyValue::String(value.into())
    }

    fn query(aggregation: Aggregation) -> MetricQuery {
        MetricQuery {
            name: "m".into(),
            start_unix_nano: 100,
            end_unix_nano: 130,
            step_nanos: 10,
            attributes: Vec::new(),
            by: Vec::new(),
            aggregation,
        }
    }

    fn agg(query: &MetricQuery) -> Aggregator {
        Aggregator::new(query, DEFAULT_METRIC_LIMITS).unwrap()
    }

    fn gauge(v: i64) -> PointValue {
        PointValue::Gauge(Number::Int(v))
    }

    fn put(a: &mut Aggregator, id: u64, time: u64, value: PointValue) {
        a.point(id, 0, time, 0, value).unwrap();
    }

    fn values(result: &MetricResult) -> Vec<Vec<Option<f64>>> {
        result.groups.iter().map(|g| g.values.clone()).collect()
    }

    fn one(a: &mut Aggregator, id: u64) {
        assert!(a.series(id, GAUGE, &[], &[]).unwrap());
    }

    #[test]
    fn step_boundaries() {
        let q = MetricQuery {
            end_unix_nano: 125,
            ..query(Aggregation::Sum)
        };
        assert_eq!(q.steps().unwrap(), 3);
        assert_eq!(q.step_bounds(0), 100..110);
        assert_eq!(q.step_bounds(2), 120..125);
        let mut a = agg(&q);
        one(&mut a, 1);
        for (t, v) in [
            (99, 1000),
            (100, 1),
            (109, 2),
            (110, 4),
            (124, 8),
            (125, 16),
        ] {
            put(&mut a, 1, t, gauge(v));
        }
        let r = a.finish();
        assert_eq!(r.timestamps_unix_nano, vec![100, 110, 120]);
        assert_eq!(values(&r), vec![vec![Some(3.0), Some(4.0), Some(8.0)]]);
    }

    #[test]
    fn empty_step_is_none() {
        let mut a = agg(&query(Aggregation::Sum));
        one(&mut a, 1);
        put(&mut a, 1, 105, gauge(1));
        put(&mut a, 1, 125, gauge(2));
        assert_eq!(values(&a.finish()), vec![vec![Some(1.0), None, Some(2.0)]]);
    }

    #[test]
    fn value_aggregations_over_two_series() {
        for (aggregation, expected) in [
            (Aggregation::Sum, 10.0),
            (Aggregation::Avg, 2.5),
            (Aggregation::Min, 1.0),
            (Aggregation::Max, 4.0),
        ] {
            let mut a = agg(&query(aggregation));
            one(&mut a, 1);
            one(&mut a, 2);
            put(&mut a, 1, 101, gauge(1));
            put(&mut a, 1, 102, gauge(4));
            put(&mut a, 2, 101, gauge(2));
            put(&mut a, 2, 102, gauge(3));
            assert_eq!(values(&a.finish())[0][0], Some(expected), "{aggregation:?}");
        }
    }

    #[test]
    fn last_sums_the_latest_point_of_each_series() {
        let mut a = agg(&query(Aggregation::Last));
        one(&mut a, 1);
        one(&mut a, 2);
        put(&mut a, 1, 101, gauge(1));
        put(&mut a, 1, 105, gauge(5));
        put(&mut a, 2, 102, gauge(10));
        put(&mut a, 1, 111, gauge(7));
        let r = a.finish();
        assert_eq!(values(&r), vec![vec![Some(15.0), Some(7.0), None]]);
    }

    #[test]
    fn skipped_points_are_not_counted() {
        let mut a = agg(&query(Aggregation::Sum));
        one(&mut a, 1);
        a.point(1, 0, 101, 1, gauge(100)).unwrap();
        put(&mut a, 1, 102, PointValue::Gauge(Number::Double(f64::NAN)));
        put(
            &mut a,
            1,
            103,
            PointValue::Gauge(Number::Double(f64::INFINITY)),
        );
        put(&mut a, 1, 104, gauge(1));
        assert_eq!(values(&a.finish()), vec![vec![Some(1.0), None, None]]);
    }

    #[test]
    fn skipped_point_does_not_block_an_earlier_time() {
        let mut a = agg(&query(Aggregation::Sum));
        one(&mut a, 1);
        a.point(1, 0, 105, 1, gauge(100)).unwrap();
        put(&mut a, 1, 103, gauge(1));
        assert_eq!(values(&a.finish())[0][0], Some(1.0));
    }

    #[test]
    fn duplicate_timestamp_keeps_the_first() {
        let mut a = agg(&query(Aggregation::Sum));
        one(&mut a, 1);
        put(&mut a, 1, 101, gauge(1));
        put(&mut a, 1, 101, gauge(5));
        assert_eq!(values(&a.finish())[0][0], Some(1.0));
    }

    #[test]
    fn up_down_counter_decrease_is_a_raw_value() {
        let kind = MetricKind::Sum {
            monotonic: false,
            temporality: Temporality::Cumulative,
        };
        let mut a = agg(&query(Aggregation::Last));
        assert!(a.series(1, kind, &[], &[]).unwrap());
        let sum = |value| PointValue::Sum {
            value: Number::Int(value),
            monotonic: false,
            temporality: Temporality::Cumulative,
        };
        put(&mut a, 1, 101, sum(10));
        put(&mut a, 1, 111, sum(4));
        assert_eq!(values(&a.finish()), vec![vec![Some(10.0), Some(4.0), None]]);
    }

    #[test]
    fn by_label_prefers_point_over_resource_and_absent_is_none() {
        let q = MetricQuery {
            by: vec!["a".into(), "b".into(), "c".into()],
            ..query(Aggregation::Sum)
        };
        let mut a = agg(&q);
        let resource = [kv("a", s("res")), kv("b", s("res-b"))];
        let point = [kv("a", s("pt")), kv("a", s("second"))];
        assert!(a.series(1, GAUGE, &resource, &point).unwrap());
        put(&mut a, 1, 101, gauge(1));
        let r = a.finish();
        assert_eq!(
            r.groups[0].labels,
            vec![
                ("a".into(), Some(s("pt"))),
                ("b".into(), Some(s("res-b"))),
                ("c".into(), None)
            ]
        );
    }

    #[test]
    fn series_sharing_labels_share_a_group_in_first_seen_order() {
        let q = MetricQuery {
            by: vec!["k".into()],
            ..query(Aggregation::Sum)
        };
        let mut a = agg(&q);
        for (id, label) in [(1, "x"), (2, "y"), (3, "x")] {
            assert!(a.series(id, GAUGE, &[], &[kv("k", s(label))]).unwrap());
            put(&mut a, id, 101, gauge(1));
        }
        let r = a.finish();
        assert_eq!(r.groups[0].labels[0].1, Some(s("x")));
        assert_eq!(
            values(&r),
            vec![vec![Some(2.0), None, None], vec![Some(1.0), None, None]]
        );
    }

    #[test]
    fn filter_matches_point_or_resource_and_checks_type() {
        let q = MetricQuery {
            attributes: vec![("code".into(), AnyValue::Int(200)), ("env".into(), s("p"))],
            ..query(Aggregation::Sum)
        };
        let mut a = agg(&q);
        let ok = a
            .series(
                1,
                GAUGE,
                &[kv("env", s("p"))],
                &[kv("code", AnyValue::Int(200))],
            )
            .unwrap();
        let wrong_type = a
            .series(2, GAUGE, &[kv("env", s("p"))], &[kv("code", s("200"))])
            .unwrap();
        assert!(ok);
        assert!(!wrong_type);
        assert!(a.tracks(1));
        assert!(!a.tracks(2));
    }

    #[test]
    fn untracked_ids_are_ignored_and_no_match_gives_no_groups() {
        let q = MetricQuery {
            attributes: vec![("x".into(), s("y"))],
            ..query(Aggregation::Sum)
        };
        let mut a = agg(&q);
        assert!(!a.series(1, GAUGE, &[], &[]).unwrap());
        put(&mut a, 1, 101, gauge(1));
        let r = a.finish();
        assert!(r.groups.is_empty());
        assert_eq!(r.timestamps_unix_nano.len(), 3);
    }

    #[test]
    fn groups_with_only_empty_steps_are_dropped() {
        let q = MetricQuery {
            by: vec!["k".into()],
            ..query(Aggregation::Sum)
        };
        let mut a = agg(&q);
        assert!(a.series(1, GAUGE, &[], &[kv("k", s("x"))]).unwrap());
        assert!(a.series(2, GAUGE, &[], &[kv("k", s("y"))]).unwrap());
        put(&mut a, 2, 101, gauge(1));
        put(&mut a, 1, 500, gauge(1));
        let r = a.finish();
        assert_eq!(r.groups.len(), 1);
        assert_eq!(r.groups[0].labels[0].1, Some(s("y")));
    }

    #[test]
    fn same_series_registered_again_counts_once() {
        let limits = MetricLimits {
            series: 1,
            ..DEFAULT_METRIC_LIMITS
        };
        let mut a = Aggregator::new(&query(Aggregation::Sum), limits).unwrap();
        for _ in 0..3 {
            assert!(a.series(1, GAUGE, &[], &[]).unwrap());
        }
        assert!(a.series(2, GAUGE, &[], &[]).is_err());
    }

    #[test]
    fn same_group_key_counts_once() {
        let limits = MetricLimits {
            groups: 1,
            ..DEFAULT_METRIC_LIMITS
        };
        let q = MetricQuery {
            by: vec!["k".into()],
            ..query(Aggregation::Sum)
        };
        let mut a = Aggregator::new(&q, limits).unwrap();
        assert!(a.series(1, GAUGE, &[], &[kv("k", s("x"))]).unwrap());
        assert!(a.series(2, GAUGE, &[], &[kv("k", s("x"))]).unwrap());
        assert!(a.series(3, GAUGE, &[], &[kv("k", s("y"))]).is_err());
    }

    #[test]
    fn tiny_byte_limit_fails() {
        let limits = MetricLimits {
            bytes: 10,
            ..DEFAULT_METRIC_LIMITS
        };
        let mut a = Aggregator::new(&query(Aggregation::Sum), limits).unwrap();
        let err = a.series(1, GAUGE, &[], &[]).unwrap_err();
        assert!(err.to_string().contains("too much memory"));
    }

    #[test]
    fn histogram_series_fails_for_value_aggregations() {
        let mut a = agg(&query(Aggregation::Sum));
        let kind = MetricKind::Histogram {
            temporality: Temporality::Delta,
        };
        let err = a.series(1, kind, &[], &[]).unwrap_err();
        assert!(err.to_string().contains("p50, p95 and p99"));
    }

    #[test]
    fn huge_start_and_step_give_one_step() {
        let q = MetricQuery {
            start_unix_nano: i64::MAX as u64 - 5,
            end_unix_nano: i64::MAX as u64 + 1,
            step_nanos: u64::MAX,
            ..query(Aggregation::Sum)
        };
        assert_eq!(q.steps().unwrap(), 1);
        assert_eq!(q.step_bounds(0), i64::MAX as u64 - 5..i64::MAX as u64 + 1);
        assert_eq!(q.step_bounds(u64::MAX).start, u64::MAX);
        let mut a = agg(&q);
        one(&mut a, 1);
        put(&mut a, 1, i64::MAX as u64, gauge(1));
        assert_eq!(values(&a.finish()), vec![vec![Some(1.0)]]);
    }

    #[test]
    fn invalid_ranges_and_steps_are_rejected() {
        let zero_step = MetricQuery {
            step_nanos: 0,
            ..query(Aggregation::Sum)
        };
        assert!(zero_step.steps().is_err());
        let backwards = MetricQuery {
            start_unix_nano: 130,
            end_unix_nano: 100,
            ..query(Aggregation::Sum)
        };
        assert!(backwards.steps().is_err());
        let many = MetricQuery {
            end_unix_nano: 100 + MAX_STEPS + 1,
            step_nanos: 1,
            ..query(Aggregation::Sum)
        };
        assert!(Aggregator::new(&many, DEFAULT_METRIC_LIMITS).is_err());
    }

    #[test]
    fn gauge_and_sum_mix_with_avg() {
        let mut a = agg(&query(Aggregation::Avg));
        assert!(a.series(1, GAUGE, &[], &[]).unwrap());
        assert!(a.series(2, COUNTER, &[], &[]).unwrap());
        put(&mut a, 1, 101, gauge(2));
        put(
            &mut a,
            2,
            102,
            PointValue::Sum {
                value: Number::Double(4.0),
                monotonic: true,
                temporality: Temporality::Cumulative,
            },
        );
        assert_eq!(values(&a.finish())[0][0], Some(3.0));
    }

    #[test]
    fn overflowing_sum_is_none() {
        let mut a = agg(&query(Aggregation::Sum));
        one(&mut a, 1);
        put(&mut a, 1, 101, PointValue::Gauge(Number::Double(f64::MAX)));
        put(&mut a, 1, 102, PointValue::Gauge(Number::Double(f64::MAX)));
        assert_eq!(values(&a.finish()), Vec::<Vec<Option<f64>>>::new());
    }

    #[test]
    fn baseline_series_is_empty() {
        assert!(agg(&query(Aggregation::Sum)).baseline_series().is_empty());
    }
}
