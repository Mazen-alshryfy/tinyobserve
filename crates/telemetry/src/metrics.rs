use std::collections::HashMap;
use std::mem::size_of;
use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::query::has;
use crate::{AnyValue, Histogram, KeyValue, Number, PointValue, QueryError, Summary, Temporality};

/// Most steps one metric query may span; larger queries are rejected.
pub const MAX_STEPS: u64 = 1000;

/// Message for a quantile outside 0 to 1.
pub const QUANTILE_RANGE: &str = "quantile must be from 0 to 1";

/// A quantile from 0 to 1, never NaN and never negative zero.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct Quantile(f64);

impl Quantile {
    /// The quantile as a fraction from 0 to 1.
    #[must_use]
    pub fn value(self) -> f64 {
        self.0
    }
}

impl TryFrom<f64> for Quantile {
    type Error = QueryError;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        if (0.0..=1.0).contains(&value) {
            Ok(Self(value + 0.0))
        } else {
            Err(QueryError::InvalidQuery(QUANTILE_RANGE))
        }
    }
}

impl From<Quantile> for f64 {
    fn from(q: Quantile) -> Self {
        q.0
    }
}

// The value is never NaN, so equality is reflexive.
impl Eq for Quantile {}

/// How the points of one step are combined into a single value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Aggregation {
    /// Sum of the points in the step.
    Sum,
    /// Mean of the points in the step.
    Avg,
    /// Smallest point in the step.
    Min,
    /// Largest point in the step.
    Max,
    /// Latest point in the step.
    Last,
    /// Increase per second over the step, for sum metrics and summaries only.
    Rate,
    /// 50th percentile estimated from histogram buckets, or the stored quantile of a summary.
    P50,
    /// 95th percentile estimated from histogram buckets, or the stored quantile of a summary.
    P95,
    /// 99th percentile estimated from histogram buckets, or the stored quantile of a summary.
    P99,
    /// Any quantile from 0 to 1; p50, p95 and p99 are shortcuts.
    Quantile(Quantile),
}

impl Aggregation {
    fn quantile(self) -> Option<f64> {
        match self {
            Self::P50 => Some(0.5),
            Self::P95 => Some(0.95),
            Self::P99 => Some(0.99),
            Self::Quantile(q) => Some(q.value()),
            _ => None,
        }
    }
}

/// Kind of a metric series, with the settings that matter when aggregating it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricKind {
    /// Instantaneous value.
    Gauge,
    /// Value that accumulates over time, like a counter.
    Sum {
        /// Whether the sum only ever increases.
        monotonic: bool,
        /// Whether points are changes or running totals.
        temporality: Temporality,
    },
    /// Distribution of recorded values.
    Histogram {
        /// Whether the buckets cover a change or a running total.
        temporality: Temporality,
    },
    /// Summary with client-side quantiles.
    Summary,
}

/// Aggregation of one metric over a time range, in fixed steps.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricQuery {
    /// Metric name to select.
    pub name: String,
    /// Inclusive.
    pub start_unix_nano: u64,
    /// Exclusive.
    pub end_unix_nano: u64,
    /// Width of one step in nanoseconds, at least 1.
    pub step_nanos: u64,
    /// Filters; each pair must equal a point attribute or a resource attribute.
    pub attributes: Vec<(String, AnyValue)>,
    /// Attribute keys that split the result into groups.
    pub by: Vec<String>,
    /// How the points of one step are combined.
    pub aggregation: Aggregation,
}

impl MetricQuery {
    /// Number of steps covering the range, the last one possibly shorter. Errors when `step_nanos` is 0 or the range is empty.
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
    #[must_use]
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

    /// Whether the attributes satisfy every filter, looking at point attributes first, then at resource attributes.
    #[must_use]
    pub fn matches(&self, resource_attributes: &[KeyValue], attributes: &[KeyValue]) -> bool {
        self.attributes
            .iter()
            .all(|(key, value)| has(attributes, key, value) || has(resource_attributes, key, value))
    }
}

/// Caps that keep one aggregation bounded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetricLimits {
    /// Most series one query may match.
    pub series: usize,
    /// Most groups the result may have.
    pub groups: usize,
    /// Estimated memory in bytes one query may use.
    pub bytes: usize,
}

/// Default caps for one aggregation.
pub const DEFAULT_METRIC_LIMITS: MetricLimits = MetricLimits {
    series: 10_000,
    groups: 100,
    bytes: 16 << 20,
};

/// One result series, identified by the values of the `by` keys.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricGroup {
    /// Value of each `by` key, `None` when the series lacks that attribute.
    pub labels: Vec<(String, Option<AnyValue>)>,
    /// One value per step, `None` where the step has no data.
    pub values: Vec<Option<f64>>,
}

/// Aggregated metric data with one value per step for each group.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricResult {
    /// Start of each step in Unix nanoseconds.
    pub timestamps_unix_nano: Vec<u64>,
    /// Groups with at least one value.
    pub groups: Vec<MetricGroup>,
}

const SERIES_BYTES: usize = 96;
const GROUP_BYTES: usize = 64;
const CELL_BYTES: usize = 24;
const NODE_BYTES: usize = 32;
const BUCKET_BYTES: usize = 16;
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
            (Aggregation::Sum | Aggregation::Avg | Aggregation::Last | Aggregation::Rate, 1..) => {
                self.value + v
            }
            _ => v,
        };
        self.count = self.count.saturating_add(1);
    }

    fn add_mean(&mut self, sum: f64, count: u64) {
        self.value += sum;
        self.count = self.count.saturating_add(count);
    }

    fn read(&self, aggregation: Aggregation, width_nanos: u64) -> Option<f64> {
        if self.count == 0 {
            return None;
        }
        let v = match aggregation {
            Aggregation::Avg => self.value / self.count as f64,
            Aggregation::Rate => self.value / (width_nanos as f64 / 1e9),
            _ => self.value,
        };
        v.is_finite().then_some(v)
    }
}

#[derive(Clone, Copy)]
struct Previous {
    value: Number,
    start_time: u64,
}

fn as_f64(n: Number) -> f64 {
    match n {
        Number::Int(i) => i as f64,
        Number::Double(d) => d,
    }
}

/// Exact when both are integers, so counters above 2^53 keep their order.
fn is_below(a: Number, b: Number) -> bool {
    match (a, b) {
        (Number::Int(a), Number::Int(b)) => a < b,
        _ => as_f64(a) < as_f64(b),
    }
}

fn difference(a: Number, b: Number) -> f64 {
    match (a, b) {
        (Number::Int(a), Number::Int(b)) => (i128::from(a) - i128::from(b)) as f64,
        _ => as_f64(a) - as_f64(b),
    }
}

/// A zero start time means unknown and never breaks continuity.
fn continues(previous_start: u64, start: u64) -> bool {
    previous_start == 0 || start == 0 || previous_start == start
}

fn increase(kind: MetricKind, previous: Option<Previous>, start: u64, n: Number) -> Option<f64> {
    let MetricKind::Sum {
        monotonic,
        temporality,
    } = kind
    else {
        return None;
    };
    if temporality == Temporality::Delta {
        return Some(as_f64(n));
    }
    let previous = previous?;
    let continues = continues(previous.start_time, start);
    if monotonic {
        Some(if continues && !is_below(n, previous.value) {
            difference(n, previous.value)
        } else {
            as_f64(n)
        })
    } else {
        continues.then(|| difference(n, previous.value))
    }
}

#[derive(Clone)]
struct HistCell {
    bounds: Vec<f64>,
    counts: Vec<u64>,
}

struct PreviousSummary {
    start_time: u64,
    count: u64,
    sum: f64,
}

struct PreviousHistogram {
    start_time: u64,
    count: u64,
    bounds: Vec<f64>,
    counts: Vec<u64>,
}

fn well_formed(h: &Histogram) -> bool {
    h.bucket_counts.len() == h.explicit_bounds.len() + 1
        && h.explicit_bounds.iter().all(|b| b.is_finite())
        && h.explicit_bounds.windows(2).all(|w| w[0] < w[1])
}

/// Prometheus `histogram_quantile` with linear interpolation inside the bucket.
fn quantile(cell: &HistCell, q: f64) -> Option<f64> {
    let total: f64 = cell.counts.iter().map(|c| *c as f64).sum();
    if total == 0.0 || cell.bounds.is_empty() {
        return None;
    }
    let rank = q * total;
    let mut before = 0.0;
    for (b, count) in cell.counts.iter().enumerate() {
        let count = *count as f64;
        if count == 0.0 || before + count < rank {
            before += count;
            continue;
        }
        let Some(upper) = cell.bounds.get(b) else {
            return cell.bounds.last().copied();
        };
        let lower = match b.checked_sub(1) {
            Some(i) => cell.bounds[i],
            None if *upper > 0.0 => 0.0,
            None => return Some(*upper),
        };
        let v = lower + (upper - lower) * (rank - before) / count;
        return v.is_finite().then_some(v);
    }
    None
}

struct SeriesState {
    kind: MetricKind,
    previous: Option<Previous>,
    previous_histogram: Option<PreviousHistogram>,
    previous_summary: Option<PreviousSummary>,
    charged_buckets: usize,
    group: usize,
    last_time: Option<u64>,
    pending: Option<(usize, f64)>,
}

struct GroupState {
    labels: Vec<(String, Option<AnyValue>)>,
    cells: Vec<Cell>,
    histograms: Vec<Option<HistCell>>,
}

/// Streaming aggregation of the series and points of one `MetricQuery`, within `MetricLimits`.
pub struct Aggregator {
    query: MetricQuery,
    limits: MetricLimits,
    steps: usize,
    used: usize,
    series: HashMap<u64, SeriesState>,
    groups: Vec<GroupState>,
    summaries: Option<bool>,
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

/// Takes the fields apart so labels borrowed from the query stay usable.
fn charge(used: &mut usize, limit: usize, bytes: usize) -> Result<(), QueryError> {
    *used = used
        .checked_add(bytes)
        .filter(|used| *used <= limit)
        .ok_or(QueryError::InvalidQuery(TOO_MUCH_MEMORY))?;
    Ok(())
}

fn labels_size(labels: &[(&str, Option<&AnyValue>)]) -> usize {
    labels
        .iter()
        .map(|(key, value)| NODE_BYTES + key.len() + value.map_or(0, size_of_value))
        .sum()
}

pub(crate) fn first_value<'a>(key: &str, lists: [&'a [KeyValue]; 2]) -> Option<&'a AnyValue> {
    lists
        .iter()
        .find_map(|list| list.iter().find(|kv| kv.key == key))
        .and_then(|kv| kv.value.as_ref())
}

impl Aggregator {
    /// Errors when the query is invalid or spans more than `MAX_STEPS` steps.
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
            steps: usize::try_from(steps).unwrap_or(usize::MAX),
            used: 0,
            series: HashMap::new(),
            groups: Vec::new(),
            summaries: None,
        })
    }

    fn charge(&mut self, bytes: usize) -> Result<(), QueryError> {
        charge(&mut self.used, self.limits.bytes, bytes)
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
        match (self.query.aggregation, kind) {
            (Aggregation::Rate, MetricKind::Sum { .. } | MetricKind::Summary) => {}
            (Aggregation::Rate, _) => {
                return Err(QueryError::InvalidQuery(
                    "rate needs a sum metric or a summary",
                ));
            }
            (a, MetricKind::Histogram { .. } | MetricKind::Summary) if a.quantile().is_some() => {}
            (a, _) if a.quantile().is_some() => {
                return Err(QueryError::InvalidQuery(
                    "quantiles need a histogram metric or a summary",
                ));
            }
            (_, MetricKind::Histogram { .. }) => {
                return Err(QueryError::InvalidQuery(
                    "histograms support only quantiles",
                ));
            }
            (Aggregation::Avg, MetricKind::Summary) => {}
            (_, MetricKind::Summary) => {
                return Err(QueryError::InvalidQuery(
                    "summaries support only quantiles, avg and rate",
                ));
            }
            _ => {}
        }
        let is_summary = kind == MetricKind::Summary;
        if *self.summaries.get_or_insert(is_summary) != is_summary {
            return Err(QueryError::InvalidQuery(
                "metric mixes summaries with other kinds, add filters",
            ));
        }
        if self.series.len() >= self.limits.series {
            return Err(QueryError::InvalidQuery(
                "query matches too many series, add filters",
            ));
        }
        let labels: Vec<(&str, Option<&AnyValue>)> = self
            .query
            .by
            .iter()
            .map(|key| {
                (
                    key.as_str(),
                    first_value(key, [attributes, resource_attributes]),
                )
            })
            .collect();
        let same = |g: &GroupState| {
            g.labels
                .iter()
                .zip(&labels)
                .all(|((k, v), (key, value))| k.as_str() == *key && v.as_ref() == *value)
        };
        let group = match self.groups.iter().position(same) {
            Some(group) => group,
            None => {
                if self.groups.len() >= self.limits.groups {
                    return Err(QueryError::InvalidQuery(
                        "query produces too many groups, add filters or fewer by labels",
                    ));
                }
                let per_step = if self.query.aggregation.quantile().is_some() {
                    CELL_BYTES + size_of::<Option<HistCell>>()
                } else {
                    CELL_BYTES
                };
                let per_step = per_step + size_of::<Option<f64>>();
                let timestamps = if self.groups.is_empty() {
                    self.steps.saturating_mul(size_of::<u64>())
                } else {
                    0
                };
                let cells = self.steps.saturating_mul(per_step);
                charge(
                    &mut self.used,
                    self.limits.bytes,
                    GROUP_BYTES
                        .saturating_add(labels_size(&labels))
                        .saturating_add(cells)
                        .saturating_add(timestamps),
                )?;
                let labels = labels
                    .into_iter()
                    .map(|(key, value)| (key.to_string(), value.cloned()))
                    .collect();
                self.groups.push(GroupState {
                    labels,
                    cells: vec![Cell::default(); self.steps],
                    histograms: if self.query.aggregation.quantile().is_some() {
                        vec![None; self.steps]
                    } else {
                        Vec::new()
                    },
                });
                self.groups.len() - 1
            }
        };
        self.charge(SERIES_BYTES)?;
        self.series.insert(
            id,
            SeriesState {
                kind,
                previous: None,
                previous_histogram: None,
                previous_summary: None,
                charged_buckets: 0,
                group,
                last_time: None,
                pending: None,
            },
        );
        Ok(true)
    }

    /// Whether a point before the range already seeded this series.
    #[must_use]
    pub fn has_baseline(&self, id: u64) -> bool {
        self.series.get(&id).is_some_and(|s| {
            s.previous.is_some() || s.previous_histogram.is_some() || s.previous_summary.is_some()
        })
    }

    /// Whether `series` accepted this series id.
    #[must_use]
    pub fn tracks(&self, id: u64) -> bool {
        self.series.contains_key(&id)
    }

    /// Series whose first in-range increase needs the point before the range.
    #[must_use]
    pub fn baseline_series(&self) -> Vec<u64> {
        let aggregation = self.query.aggregation;
        let mut ids: Vec<u64> = self
            .series
            .iter()
            .filter(|(_, state)| match state.kind {
                MetricKind::Sum { temporality, .. } => {
                    aggregation == Aggregation::Rate && temporality != Temporality::Delta
                }
                MetricKind::Histogram { temporality } => {
                    aggregation.quantile().is_some() && temporality != Temporality::Delta
                }
                MetricKind::Summary => matches!(aggregation, Aggregation::Rate | Aggregation::Avg),
                MetricKind::Gauge => false,
            })
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Feeds one point of a series accepted by `series`. Out-of-order, non-finite, flagged or out-of-range points are skipped; points before the range only seed baselines.
    pub fn point(
        &mut self,
        id: u64,
        start_time_unix_nano: u64,
        time_unix_nano: u64,
        flags: u32,
        value: PointValue,
    ) -> Result<(), QueryError> {
        let n = match value {
            PointValue::Gauge(n) | PointValue::Sum { value: n, .. } => n,
            PointValue::Histogram { histogram, .. } => {
                return self.histogram_point(
                    id,
                    start_time_unix_nano,
                    time_unix_nano,
                    flags,
                    histogram,
                );
            }
            PointValue::Summary(s) => {
                return self.summary_point(id, start_time_unix_nano, time_unix_nano, flags, &s);
            }
        };
        let v = as_f64(n);
        let Some(state) = self.series.get_mut(&id) else {
            return Ok(());
        };
        if self.query.aggregation.quantile().is_some() {
            return Ok(());
        }
        if flags & 1 != 0 || !v.is_finite() || state.last_time.is_some_and(|t| time_unix_nano <= t)
        {
            return Ok(());
        }
        let query = &self.query;
        if time_unix_nano >= query.end_unix_nano {
            return Ok(());
        }
        let rate = query.aggregation == Aggregation::Rate;
        if time_unix_nano < query.start_unix_nano {
            if rate && state.previous.is_none() {
                state.previous = Some(Previous {
                    value: n,
                    start_time: start_time_unix_nano,
                });
                state.last_time = Some(time_unix_nano);
            }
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
        if rate {
            let previous = state.previous.replace(Previous {
                value: n,
                start_time: start_time_unix_nano,
            });
            if let Some(inc) = increase(state.kind, previous, start_time_unix_nano, n) {
                cell.add(Aggregation::Rate, inc);
            }
        } else if query.aggregation == Aggregation::Last {
            if let Some((step, previous)) = state.pending.take_if(|(step, _)| *step != index) {
                group.cells[step].add(Aggregation::Last, previous);
            }
            state.pending = Some((index, v));
        } else {
            cell.add(query.aggregation, v);
        }
        Ok(())
    }

    fn summary_point(
        &mut self,
        id: u64,
        start_time: u64,
        time: u64,
        flags: u32,
        s: &Summary,
    ) -> Result<(), QueryError> {
        let Some(state) = self.series.get_mut(&id) else {
            return Ok(());
        };
        let query = &self.query;
        let aggregation = query.aggregation;
        let flagged = flags & 1 != 0;
        let unusable = flagged || (aggregation == Aggregation::Avg && !s.sum.is_finite());
        if state.last_time.is_some_and(|t| t >= time) || time >= query.end_unix_nano {
            return Ok(());
        }
        if time < query.start_unix_nano {
            let seeds = matches!(aggregation, Aggregation::Rate | Aggregation::Avg);
            if seeds && !unusable && state.previous_summary.is_none() {
                state.previous_summary = Some(PreviousSummary {
                    start_time,
                    count: s.count,
                    sum: s.sum,
                });
                state.last_time = Some(time);
            }
            return Ok(());
        }
        let index = (time - query.start_unix_nano) / query.step_nanos;
        let Ok(index) = usize::try_from(index) else {
            return Ok(());
        };
        let Some(cell) = self.groups[state.group].cells.get_mut(index) else {
            return Ok(());
        };
        if let Some(q) = aggregation.quantile() {
            if flagged {
                return Ok(());
            }
            state.last_time = Some(time);
            let Some((_, v)) = s
                .quantiles
                .iter()
                .find(|(k, _)| (k + 0.0).total_cmp(&(q + 0.0)).is_eq())
            else {
                return Err(QueryError::MissingQuantile {
                    wanted: q,
                    available: s.quantiles.iter().map(|(k, _)| *k).collect(),
                });
            };
            if v.is_finite() {
                cell.add(Aggregation::Max, *v);
            }
            return Ok(());
        }
        state.last_time = Some(time);
        if unusable {
            return Ok(());
        }
        let previous = state.previous_summary.replace(PreviousSummary {
            start_time,
            count: s.count,
            sum: s.sum,
        });
        let Some(p) = previous else {
            return Ok(());
        };
        let reset = !continues(p.start_time, start_time) || s.count < p.count;
        let (dcount, dsum) = if reset {
            (s.count, s.sum)
        } else {
            (s.count - p.count, s.sum - p.sum)
        };
        if aggregation == Aggregation::Rate {
            cell.add(Aggregation::Rate, dcount as f64);
        } else if dcount != 0 && dsum.is_finite() {
            cell.add_mean(dsum, dcount);
        }
        Ok(())
    }

    fn histogram_point(
        &mut self,
        id: u64,
        start_time: u64,
        time: u64,
        flags: u32,
        h: Histogram,
    ) -> Result<(), QueryError> {
        let Some(state) = self.series.get(&id) else {
            return Ok(());
        };
        if self.query.aggregation.quantile().is_none()
            || flags & 1 != 0
            || state.last_time.is_some_and(|t| time <= t)
            || !well_formed(&h)
            || time >= self.query.end_unix_nano
        {
            return Ok(());
        }
        let delta = matches!(
            state.kind,
            MetricKind::Histogram {
                temporality: Temporality::Delta
            }
        );
        if time < self.query.start_unix_nano {
            if !delta && state.previous_histogram.is_none() {
                self.store_previous(id, start_time, time, h)?;
            }
            return Ok(());
        }
        let index = (time - self.query.start_unix_nano) / self.query.step_nanos;
        let Ok(index) = usize::try_from(index) else {
            return Ok(());
        };
        if index >= self.steps {
            return Ok(());
        }
        let group = state.group;
        let increase = if delta {
            Some(h.bucket_counts.clone())
        } else {
            state.previous_histogram.as_ref().and_then(|p| {
                let same_bounds = p.bounds == h.explicit_bounds;
                let shrank =
                    h.count < p.count || h.bucket_counts.iter().zip(&p.counts).any(|(a, b)| a < b);
                if !continues(p.start_time, start_time) || (same_bounds && shrank) {
                    Some(h.bucket_counts.clone())
                } else if !same_bounds {
                    None
                } else {
                    Some(
                        h.bucket_counts
                            .iter()
                            .zip(&p.counts)
                            .map(|(a, b)| a - b)
                            .collect(),
                    )
                }
            })
        };
        if let Some(increase) = increase {
            self.add_histogram(group, index, &h.explicit_bounds, increase)?;
        }
        if delta {
            if let Some(state) = self.series.get_mut(&id) {
                state.last_time = Some(time);
            }
            Ok(())
        } else {
            self.store_previous(id, start_time, time, h)
        }
    }

    fn store_previous(
        &mut self,
        id: u64,
        start_time: u64,
        time: u64,
        h: Histogram,
    ) -> Result<(), QueryError> {
        let buckets = h.bucket_counts.len();
        let charged = self.series.get(&id).map_or(0, |s| s.charged_buckets);
        self.charge(buckets.saturating_sub(charged).saturating_mul(BUCKET_BYTES))?;
        if let Some(state) = self.series.get_mut(&id) {
            state.charged_buckets = charged.max(buckets);
            state.last_time = Some(time);
            state.previous_histogram = Some(PreviousHistogram {
                start_time,
                count: h.count,
                bounds: h.explicit_bounds,
                counts: h.bucket_counts,
            });
        }
        Ok(())
    }

    fn add_histogram(
        &mut self,
        group: usize,
        index: usize,
        bounds: &[f64],
        counts: Vec<u64>,
    ) -> Result<(), QueryError> {
        const OVERFLOW: QueryError = QueryError::InvalidQuery("histogram bucket counts overflow");
        if self.groups[group].histograms[index].is_none() {
            self.charge(counts.len().saturating_mul(BUCKET_BYTES))?;
            self.groups[group].histograms[index] = Some(HistCell {
                bounds: bounds.to_vec(),
                counts,
            });
            return Ok(());
        }
        let Some(cell) = self.groups[group].histograms[index].as_mut() else {
            return Ok(());
        };
        let same = cell.bounds == bounds;
        for (i, count) in counts.into_iter().enumerate() {
            let target = if same {
                i
            } else {
                let upper = bounds.get(i).copied().unwrap_or(f64::INFINITY);
                cell.bounds.partition_point(|b| *b < upper)
            };
            let slot = &mut cell.counts[target];
            *slot = slot.checked_add(count).ok_or(OVERFLOW)?;
        }
        Ok(())
    }

    /// Ends the aggregation: one value per step for each group, dropping groups with no value.
    #[must_use]
    pub fn finish(mut self) -> MetricResult {
        for state in self.series.values() {
            if let Some((step, v)) = state.pending {
                self.groups[state.group].cells[step].add(Aggregation::Last, v);
            }
        }
        let aggregation = self.query.aggregation;
        let summaries = self.summaries;
        let groups = self
            .groups
            .into_iter()
            .map(|g| MetricGroup {
                labels: g.labels,
                values: match aggregation.quantile() {
                    Some(_) if summaries == Some(true) => g
                        .cells
                        .iter()
                        .map(|c| c.read(Aggregation::Max, 0))
                        .collect(),
                    Some(q) => g
                        .histograms
                        .iter()
                        .map(|c| c.as_ref().and_then(|c| quantile(c, q)))
                        .collect(),
                    None => g
                        .cells
                        .iter()
                        .zip(0u64..)
                        .map(|(c, i)| {
                            let width = self.query.step_bounds(i);
                            c.read(aggregation, width.end - width.start)
                        })
                        .collect(),
                },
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
        assert!(
            err.to_string()
                .contains("histograms support only quantiles")
        );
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

    const SEC: u64 = 1_000_000_000;

    fn rate_query() -> MetricQuery {
        MetricQuery {
            start_unix_nano: 100 * SEC,
            end_unix_nano: 130 * SEC,
            step_nanos: 10 * SEC,
            ..query(Aggregation::Rate)
        }
    }

    fn kind(monotonic: bool, temporality: Temporality) -> MetricKind {
        MetricKind::Sum {
            monotonic,
            temporality,
        }
    }

    fn cum(value: i64) -> PointValue {
        sum_point(value, true, Temporality::Cumulative)
    }

    fn sum_point(value: i64, monotonic: bool, temporality: Temporality) -> PointValue {
        PointValue::Sum {
            value: Number::Int(value),
            monotonic,
            temporality,
        }
    }

    /// `at` is in seconds.
    fn rate_put(a: &mut Aggregator, id: u64, start: u64, at: u64, value: PointValue) {
        a.point(id, start, at * SEC, 0, value).unwrap();
    }

    fn rate_of(a: Aggregator) -> Vec<Option<f64>> {
        a.finish()
            .groups
            .into_iter()
            .next()
            .map(|g| g.values)
            .unwrap_or_default()
    }

    fn counter(q: &MetricQuery, k: MetricKind) -> Aggregator {
        let mut a = agg(q);
        assert!(a.series(1, k, &[], &[]).unwrap());
        a
    }

    #[test]
    fn continues_truth_table() {
        for (p, s, expected) in [
            (0, 0, true),
            (0, 5, true),
            (5, 0, true),
            (5, 5, true),
            (5, 6, false),
        ] {
            assert_eq!(continues(p, s), expected, "{p} {s}");
        }
    }

    #[test]
    fn steady_counter_has_a_constant_rate() {
        let mut a = counter(&rate_query(), kind(true, Temporality::Cumulative));
        for (at, v) in [(95, 0), (105, 100), (115, 200), (125, 300)] {
            rate_put(&mut a, 1, 1, at, cum(v));
        }
        assert_eq!(rate_of(a), vec![Some(10.0), Some(10.0), Some(10.0)]);
    }

    #[test]
    fn restart_by_value_drop_credits_the_new_value() {
        let mut a = counter(&rate_query(), kind(true, Temporality::Cumulative));
        for (at, v) in [(95, 500), (105, 600), (115, 30), (125, 130)] {
            rate_put(&mut a, 1, 1, at, cum(v));
        }
        assert_eq!(rate_of(a), vec![Some(10.0), Some(3.0), Some(10.0)]);
    }

    #[test]
    fn restart_by_start_time_with_a_higher_value() {
        let mut a = counter(&rate_query(), kind(true, Temporality::Cumulative));
        rate_put(&mut a, 1, 1, 95, cum(100));
        rate_put(&mut a, 1, 2, 105, cum(150));
        assert_eq!(rate_of(a)[0], Some(15.0));
    }

    #[test]
    fn unspecified_temporality_behaves_like_cumulative() {
        let mut a = counter(&rate_query(), kind(true, Temporality::Unspecified));
        let p = |v| sum_point(v, true, Temporality::Unspecified);
        rate_put(&mut a, 1, 0, 95, p(500));
        rate_put(&mut a, 1, 0, 105, p(20));
        assert_eq!(rate_of(a)[0], Some(2.0));
    }

    #[test]
    fn non_monotonic_unspecified_decrease_is_not_a_reset() {
        let mut a = counter(&rate_query(), kind(false, Temporality::Unspecified));
        let p = |v| sum_point(v, false, Temporality::Unspecified);
        rate_put(&mut a, 1, 0, 95, p(100));
        rate_put(&mut a, 1, 0, 105, p(60));
        assert_eq!(rate_of(a)[0], Some(-4.0));
    }

    #[test]
    fn up_down_counter_decrease_is_a_negative_rate() {
        let k = kind(false, Temporality::Cumulative);
        let mut a = counter(&rate_query(), k);
        let p = |v| sum_point(v, false, Temporality::Cumulative);
        rate_put(&mut a, 1, 1, 95, p(100));
        rate_put(&mut a, 1, 1, 105, p(60));
        assert_eq!(rate_of(a)[0], Some(-4.0));
    }

    #[test]
    fn up_down_counter_with_a_new_start_time_makes_a_new_baseline() {
        let k = kind(false, Temporality::Cumulative);
        let mut a = counter(&rate_query(), k);
        let p = |v| sum_point(v, false, Temporality::Cumulative);
        rate_put(&mut a, 1, 1, 95, p(100));
        rate_put(&mut a, 1, 2, 105, p(10));
        rate_put(&mut a, 1, 2, 115, p(30));
        assert_eq!(rate_of(a), vec![None, Some(2.0), None]);
    }

    #[test]
    fn delta_sum_is_the_sum_over_the_width() {
        let k = kind(true, Temporality::Delta);
        let mut a = counter(&rate_query(), k);
        let p = |v| sum_point(v, true, Temporality::Delta);
        rate_put(&mut a, 1, 0, 101, p(30));
        rate_put(&mut a, 1, 0, 102, p(20));
        assert_eq!(rate_of(a)[0], Some(5.0));
    }

    #[test]
    fn baseline_older_than_a_step_seeds_the_first_step() {
        let mut a = counter(&rate_query(), kind(true, Temporality::Cumulative));
        rate_put(&mut a, 1, 1, 40, cum(100));
        rate_put(&mut a, 1, 1, 105, cum(150));
        assert_eq!(rate_of(a), vec![Some(5.0), None, None]);
    }

    #[test]
    fn only_the_first_baseline_point_counts() {
        let mut a = counter(&rate_query(), kind(true, Temporality::Cumulative));
        rate_put(&mut a, 1, 1, 40, cum(100));
        rate_put(&mut a, 1, 1, 50, cum(1000));
        rate_put(&mut a, 1, 1, 105, cum(150));
        assert_eq!(rate_of(a)[0], Some(5.0));
    }

    #[test]
    fn first_point_without_a_baseline_contributes_nothing() {
        let mut a = counter(&rate_query(), kind(true, Temporality::Cumulative));
        rate_put(&mut a, 1, 1, 105, cum(100));
        assert!(rate_of(a).is_empty());
    }

    #[test]
    fn partial_last_step_uses_its_real_width() {
        let q = MetricQuery {
            end_unix_nano: 125 * SEC,
            ..rate_query()
        };
        let mut a = counter(&q, kind(true, Temporality::Cumulative));
        rate_put(&mut a, 1, 1, 115, cum(0));
        rate_put(&mut a, 1, 1, 124, cum(10));
        assert_eq!(rate_of(a), vec![None, None, Some(2.0)]);
    }

    #[test]
    fn rate_rejects_gauges_and_histograms() {
        let mut a = agg(&rate_query());
        for k in [
            GAUGE,
            MetricKind::Histogram {
                temporality: Temporality::Delta,
            },
        ] {
            let err = a.series(1, k, &[], &[]).unwrap_err();
            assert!(err.to_string().contains("rate needs a sum metric"));
        }
    }

    #[test]
    fn zero_start_times_never_reset() {
        let mut a = counter(&rate_query(), kind(true, Temporality::Cumulative));
        rate_put(&mut a, 1, 0, 95, cum(100));
        rate_put(&mut a, 1, 0, 105, cum(150));
        rate_put(&mut a, 1, 0, 115, cum(250));
        assert_eq!(rate_of(a), vec![Some(5.0), Some(10.0), None]);
    }

    #[test]
    fn start_time_known_after_unknown_does_not_reset() {
        let mut a = counter(&rate_query(), kind(true, Temporality::Cumulative));
        rate_put(&mut a, 1, 0, 95, cum(100));
        rate_put(&mut a, 1, 7, 105, cum(150));
        assert_eq!(rate_of(a)[0], Some(5.0));
    }

    #[test]
    fn monotonic_and_non_monotonic_sums_add_in_a_group() {
        let mut a = agg(&rate_query());
        assert!(
            a.series(1, kind(true, Temporality::Cumulative), &[], &[])
                .unwrap()
        );
        assert!(
            a.series(2, kind(false, Temporality::Cumulative), &[], &[])
                .unwrap()
        );
        rate_put(&mut a, 1, 1, 95, cum(0));
        rate_put(&mut a, 1, 1, 105, cum(100));
        let p = |v| sum_point(v, false, Temporality::Cumulative);
        rate_put(&mut a, 2, 1, 95, p(50));
        rate_put(&mut a, 2, 1, 105, p(30));
        assert_eq!(rate_of(a)[0], Some(8.0));
    }

    #[test]
    fn baseline_series_lists_cumulative_and_unspecified_sums_only() {
        let mut a = agg(&rate_query());
        assert!(
            a.series(9, kind(true, Temporality::Cumulative), &[], &[])
                .unwrap()
        );
        assert!(
            a.series(3, kind(false, Temporality::Unspecified), &[], &[])
                .unwrap()
        );
        assert!(
            a.series(5, kind(true, Temporality::Delta), &[], &[])
                .unwrap()
        );
        assert_eq!(a.baseline_series(), vec![3, 9]);
        let mut v = agg(&query(Aggregation::Sum));
        assert!(v.series(1, COUNTER, &[], &[]).unwrap());
        assert!(v.baseline_series().is_empty());
    }

    #[test]
    fn non_finite_rate_is_none() {
        let k = kind(true, Temporality::Delta);
        let mut a = counter(&rate_query(), k);
        let big = PointValue::Sum {
            value: Number::Double(f64::MAX),
            monotonic: true,
            temporality: Temporality::Delta,
        };
        rate_put(&mut a, 1, 0, 101, big.clone());
        rate_put(&mut a, 1, 0, 102, big);
        assert!(rate_of(a).is_empty());
    }

    const CUMULATIVE: MetricKind = MetricKind::Histogram {
        temporality: Temporality::Cumulative,
    };
    const DELTA: MetricKind = MetricKind::Histogram {
        temporality: Temporality::Delta,
    };

    fn pq(aggregation: Aggregation) -> MetricQuery {
        MetricQuery {
            aggregation,
            ..rate_query()
        }
    }

    fn hist(bounds: &[f64], counts: &[u64]) -> Histogram {
        Histogram {
            count: counts.iter().sum(),
            sum: None,
            min: None,
            max: None,
            bucket_counts: counts.to_vec(),
            explicit_bounds: bounds.to_vec(),
        }
    }

    /// `at` is in seconds.
    fn hput(a: &mut Aggregator, id: u64, start: u64, at: u64, h: Histogram) {
        a.point(
            id,
            start,
            at * SEC,
            0,
            PointValue::Histogram {
                histogram: h,
                temporality: Temporality::Cumulative,
            },
        )
        .unwrap();
    }

    fn histogram_series(aggregation: Aggregation, kind: MetricKind) -> Aggregator {
        let mut a = agg(&pq(aggregation));
        assert!(a.series(1, kind, &[], &[]).unwrap());
        a
    }

    fn assert_close(actual: Option<f64>, expected: f64) {
        let actual = actual.unwrap();
        assert!((actual - expected).abs() < 1e-9, "{actual} != {expected}");
    }

    #[test]
    fn worked_example() {
        for (aggregation, expected) in [
            (Aggregation::P50, 0.3),
            (Aggregation::P95, 0.75),
            (Aggregation::P99, 0.95),
        ] {
            let mut a = histogram_series(aggregation, DELTA);
            hput(&mut a, 1, 0, 101, hist(&[0.1, 0.5, 1.0], &[10, 80, 10, 0]));
            assert_close(rate_of(a)[0], expected);
        }
    }

    #[test]
    fn any_quantile_on_a_histogram() {
        let run = |aggregation| {
            let mut a = histogram_series(aggregation, DELTA);
            hput(&mut a, 1, 0, 101, hist(&[0.1, 0.5, 1.0], &[10, 80, 10, 0]));
            rate_of(a)[0]
        };
        let q = |v| Aggregation::Quantile(Quantile::try_from(v).unwrap());
        // rank 90 falls in the (0.1, 0.5] bucket: 0.1 + 0.4 * (90 - 10) / 80
        assert_close(run(q(0.9)), 0.5);
        assert_eq!(run(q(0.95)), run(Aggregation::P95));
        assert_eq!(run(q(0.5)), run(Aggregation::P50));
        assert_eq!(run(q(0.99)), run(Aggregation::P99));
    }

    #[test]
    fn quantile_zero_and_one_on_a_histogram() {
        for (q, expected) in [(0.0, 1.0), (1.0, 2.0)] {
            let aggregation = Aggregation::Quantile(Quantile::try_from(q).unwrap());
            let mut a = histogram_series(aggregation, DELTA);
            hput(&mut a, 1, 0, 101, hist(&[1.0, 2.0], &[0, 4, 0]));
            assert_close(rate_of(a)[0], expected);
        }
    }

    #[test]
    fn only_the_inf_bucket_gives_the_highest_bound() {
        let mut a = histogram_series(Aggregation::P50, DELTA);
        hput(&mut a, 1, 0, 101, hist(&[1.0, 2.0], &[0, 0, 5]));
        assert_close(rate_of(a)[0], 2.0);
    }

    #[test]
    fn first_bucket_interpolates_from_zero() {
        let mut a = histogram_series(Aggregation::P50, DELTA);
        hput(&mut a, 1, 0, 101, hist(&[10.0, 20.0], &[4, 0, 0]));
        assert_close(rate_of(a)[0], 5.0);
    }

    #[test]
    fn non_positive_first_bound_is_the_result() {
        let mut a = histogram_series(Aggregation::P50, DELTA);
        hput(&mut a, 1, 0, 101, hist(&[-1.0, 5.0], &[4, 0, 0]));
        assert_close(rate_of(a)[0], -1.0);
    }

    #[test]
    fn no_bounds_or_no_counts_is_none() {
        let mut a = histogram_series(Aggregation::P50, DELTA);
        hput(&mut a, 1, 0, 101, hist(&[], &[3]));
        hput(&mut a, 1, 0, 111, hist(&[1.0], &[0, 0]));
        assert!(rate_of(a).is_empty());
    }

    #[test]
    fn baseline_before_start_seeds_the_first_step() {
        let mut a = histogram_series(Aggregation::P50, CUMULATIVE);
        hput(&mut a, 1, 1, 40, hist(&[1.0], &[10, 10]));
        hput(&mut a, 1, 1, 105, hist(&[1.0], &[20, 10]));
        assert_close(rate_of(a)[0], 0.5);
    }

    #[test]
    fn count_drop_resets_without_negatives() {
        let mut a = histogram_series(Aggregation::P50, CUMULATIVE);
        hput(&mut a, 1, 1, 95, hist(&[1.0], &[10, 10]));
        hput(&mut a, 1, 1, 105, hist(&[1.0], &[2, 0]));
        assert_close(rate_of(a)[0], 0.5);
    }

    #[test]
    fn start_time_change_resets() {
        let mut a = histogram_series(Aggregation::P50, CUMULATIVE);
        hput(&mut a, 1, 1, 95, hist(&[1.0], &[10, 10]));
        hput(&mut a, 1, 2, 105, hist(&[1.0], &[15, 12]));
        assert_close(rate_of(a)[0], 0.9);
    }

    #[test]
    fn bucket_decrease_resets_even_with_unknown_start_time() {
        let mut a = histogram_series(Aggregation::P50, CUMULATIVE);
        hput(&mut a, 1, 0, 95, hist(&[1.0], &[10, 10]));
        hput(&mut a, 1, 0, 105, hist(&[1.0], &[25, 5]));
        assert_close(rate_of(a)[0], 0.6);
    }

    #[test]
    fn changed_bounds_make_a_new_baseline() {
        let mut a = histogram_series(Aggregation::P50, CUMULATIVE);
        hput(&mut a, 1, 1, 95, hist(&[1.0], &[10, 10]));
        hput(&mut a, 1, 1, 105, hist(&[2.0], &[20, 20]));
        hput(&mut a, 1, 1, 115, hist(&[2.0], &[30, 20]));
        let values = rate_of(a);
        assert_eq!(values[0], None);
        assert_close(values[1], 1.0);
    }

    #[test]
    fn two_series_in_a_group_are_added() {
        let mut a = agg(&pq(Aggregation::P50));
        assert!(a.series(1, DELTA, &[], &[]).unwrap());
        assert!(a.series(2, DELTA, &[], &[]).unwrap());
        hput(&mut a, 1, 0, 101, hist(&[1.0, 2.0], &[10, 0, 0]));
        hput(&mut a, 2, 0, 102, hist(&[1.0, 2.0], &[0, 10, 0]));
        assert_close(rate_of(a)[0], 1.0);
    }

    #[test]
    fn cumulative_and_delta_mix_in_a_group() {
        let mut a = agg(&pq(Aggregation::P50));
        assert!(a.series(1, DELTA, &[], &[]).unwrap());
        assert!(a.series(2, CUMULATIVE, &[], &[]).unwrap());
        hput(&mut a, 1, 0, 101, hist(&[1.0, 2.0], &[10, 0, 0]));
        hput(&mut a, 2, 1, 95, hist(&[1.0, 2.0], &[5, 5, 0]));
        hput(&mut a, 2, 1, 105, hist(&[1.0, 2.0], &[5, 15, 0]));
        assert_close(rate_of(a)[0], 1.0);
    }

    #[test]
    fn differing_bounds_are_remapped_to_the_first_cell_bounds() {
        let mut a = histogram_series(Aggregation::P50, DELTA);
        a.add_histogram(0, 0, &[1.0, 2.0], vec![1, 1, 1]).unwrap();
        a.add_histogram(0, 0, &[1.5, 3.0], vec![2, 3, 4]).unwrap();
        let cell = a.groups[0].histograms[0].as_ref().unwrap();
        assert_eq!(cell.counts, vec![1, 3, 8]);
    }

    #[test]
    fn malformed_histograms_are_skipped_and_not_remembered() {
        for bad in [
            hist(&[1.0, 2.0], &[1, 1]),
            hist(&[2.0, 1.0], &[1, 1, 1]),
            hist(&[1.0, 1.0], &[1, 1, 1]),
            hist(&[f64::NAN], &[1, 1]),
            hist(&[f64::INFINITY], &[1, 1]),
        ] {
            let mut a = histogram_series(Aggregation::P50, DELTA);
            hput(&mut a, 1, 0, 101, bad);
            assert!(rate_of(a).is_empty());
        }
        let mut a = histogram_series(Aggregation::P50, CUMULATIVE);
        hput(&mut a, 1, 1, 95, hist(&[1.0], &[10, 10]));
        hput(&mut a, 1, 1, 100, hist(&[1.0], &[1]));
        hput(&mut a, 1, 1, 105, hist(&[1.0], &[20, 10]));
        assert_close(rate_of(a)[0], 0.5);
    }

    #[test]
    fn bucket_count_overflow_fails() {
        let mut a = histogram_series(Aggregation::P50, DELTA);
        hput(&mut a, 1, 0, 101, hist(&[1.0], &[u64::MAX, 0]));
        let err = a
            .point(
                1,
                0,
                102 * SEC,
                0,
                PointValue::Histogram {
                    histogram: hist(&[1.0], &[1, 0]),
                    temporality: Temporality::Delta,
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("overflow"));
    }

    #[test]
    fn a_huge_bounds_vector_hits_the_byte_limit() {
        let limits = MetricLimits {
            bytes: 10_000,
            ..DEFAULT_METRIC_LIMITS
        };
        let mut a = Aggregator::new(&pq(Aggregation::P50), limits).unwrap();
        assert!(a.series(1, DELTA, &[], &[]).unwrap());
        let bounds: Vec<f64> = (0..10_000).map(f64::from).collect();
        let h = hist(&bounds, &vec![1; 10_001]);
        let err = a
            .point(
                1,
                0,
                101 * SEC,
                0,
                PointValue::Histogram {
                    histogram: h,
                    temporality: Temporality::Delta,
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("too much memory"));
    }

    #[test]
    fn percentiles_need_a_histogram_metric() {
        let mut a = agg(&pq(Aggregation::P95));
        for k in [GAUGE, COUNTER] {
            let err = a.series(1, k, &[], &[]).unwrap_err();
            assert!(err.to_string().contains("need a histogram metric"));
        }
    }

    #[test]
    fn baseline_series_for_percentiles_lists_cumulative_and_unspecified() {
        let mut a = agg(&pq(Aggregation::P99));
        let unspecified = MetricKind::Histogram {
            temporality: Temporality::Unspecified,
        };
        assert!(a.series(7, CUMULATIVE, &[], &[]).unwrap());
        assert!(a.series(2, unspecified, &[], &[]).unwrap());
        assert!(a.series(4, DELTA, &[], &[]).unwrap());
        assert_eq!(a.baseline_series(), vec![2, 7]);
    }

    #[test]
    fn result_bytes_are_charged_at_registration() {
        let limits = MetricLimits {
            bytes: GROUP_BYTES + 3 * CELL_BYTES + SERIES_BYTES,
            ..DEFAULT_METRIC_LIMITS
        };
        let mut a = Aggregator::new(&query(Aggregation::Sum), limits).unwrap();
        assert!(a.series(1, GAUGE, &[], &[]).is_err());
        let enough = MetricLimits {
            bytes: GROUP_BYTES + 3 * (CELL_BYTES + 16) + 3 * 8 + SERIES_BYTES,
            ..DEFAULT_METRIC_LIMITS
        };
        let mut a = Aggregator::new(&query(Aggregation::Sum), enough).unwrap();
        assert!(a.series(1, GAUGE, &[], &[]).unwrap());
    }

    #[test]
    fn counter_decrease_above_2_pow_53_is_a_reset() {
        let mut a = counter(&rate_query(), kind(true, Temporality::Cumulative));
        rate_put(&mut a, 1, 1, 95, cum(9_007_199_254_740_993));
        rate_put(&mut a, 1, 1, 105, cum(9_007_199_254_740_992));
        assert_eq!(rate_of(a)[0], Some(9_007_199_254_740_992.0 / 10.0));
    }

    #[test]
    fn up_down_difference_above_2_pow_53_is_exact() {
        let k = kind(false, Temporality::Cumulative);
        let mut a = counter(&rate_query(), k);
        let p = |v| sum_point(v, false, Temporality::Cumulative);
        rate_put(&mut a, 1, 1, 95, p(9_007_199_254_740_993));
        rate_put(&mut a, 1, 1, 105, p(9_007_199_254_740_995));
        assert_eq!(rate_of(a)[0], Some(0.2));
    }

    const SUMMARY: MetricKind = MetricKind::Summary;

    fn summary(count: u64, sum: f64, quantiles: &[(f64, f64)]) -> PointValue {
        PointValue::Summary(Summary {
            count,
            sum,
            quantiles: quantiles.to_vec(),
        })
    }

    fn quantile_summary(p50: f64, p95: f64, p99: f64) -> PointValue {
        summary(1, 1.0, &[(0.5, p50), (0.95, p95), (0.99, p99)])
    }

    fn summary_agg(aggregation: Aggregation, q: &MetricQuery) -> Aggregator {
        let q = MetricQuery {
            aggregation,
            ..q.clone()
        };
        let mut a = agg(&q);
        assert!(a.series(1, SUMMARY, &[], &[]).unwrap());
        a
    }

    #[test]
    fn summary_quantiles_return_the_stored_value() {
        for (aggregation, expected) in [
            (Aggregation::P50, 1.0),
            (Aggregation::P95, 2.0),
            (Aggregation::P99, 3.0),
        ] {
            let mut a = summary_agg(aggregation, &query(aggregation));
            put(&mut a, 1, 105, quantile_summary(1.0, 2.0, 3.0));
            assert_eq!(values(&a.finish()), vec![vec![Some(expected), None, None]]);
        }
    }

    #[test]
    fn summary_quantile_is_the_largest_across_points_and_series() {
        let mut a = summary_agg(Aggregation::P95, &query(Aggregation::P95));
        assert!(a.series(2, SUMMARY, &[], &[]).unwrap());
        put(&mut a, 1, 101, quantile_summary(0.0, 4.0, 0.0));
        put(&mut a, 1, 102, quantile_summary(0.0, 2.0, 0.0));
        put(&mut a, 2, 103, quantile_summary(0.0, 9.0, 0.0));
        put(&mut a, 2, 104, quantile_summary(0.0, 1.0, 0.0));
        assert_eq!(values(&a.finish()), vec![vec![Some(9.0), None, None]]);
    }

    #[test]
    fn summaries_reject_other_aggregations() {
        for aggregation in [
            Aggregation::Max,
            Aggregation::Sum,
            Aggregation::Min,
            Aggregation::Last,
        ] {
            let mut a = agg(&query(aggregation));
            let err = a.series(1, SUMMARY, &[], &[]).unwrap_err();
            assert!(err.to_string().contains("support only quantiles"));
        }
    }

    #[test]
    fn any_quantile_on_a_summary() {
        let q = |v| Aggregation::Quantile(Quantile::try_from(v).unwrap());
        let run = |asked, stored: &[(f64, f64)]| {
            let mut a = summary_agg(q(asked), &query(q(asked)));
            a.point(1, 0, 105, 0, summary(1, 1.0, stored))
                .map(|()| values(&a.finish()))
        };
        assert_eq!(
            run(0.75, &[(0.75, 7.0)]).unwrap(),
            vec![vec![Some(7.0), None, None]]
        );
        assert_eq!(
            run(0.9, &[(0.75, 7.0)]).unwrap_err().to_string(),
            "summary has no 0.9 quantile, it has 0.75"
        );
        assert_eq!(
            run(-0.0, &[(0.0, 1.0)]).unwrap(),
            vec![vec![Some(1.0), None, None]]
        );
        assert_eq!(
            run(0.0, &[(-0.0, 1.0)]).unwrap(),
            vec![vec![Some(1.0), None, None]]
        );
    }

    #[test]
    fn quantile_range_is_validated() {
        for ok in [0.0, 1.0, 0.5] {
            assert!(Quantile::try_from(ok).is_ok());
        }
        for bad in [-0.1, 1.5, f64::NAN, f64::INFINITY] {
            let err = Quantile::try_from(bad).unwrap_err();
            assert!(matches!(err, QueryError::InvalidQuery(QUANTILE_RANGE)));
        }
        let zero = Quantile::try_from(-0.0).unwrap();
        assert!(zero.value().is_sign_positive());
        assert_eq!(zero, Quantile::try_from(0.0).unwrap());
    }

    #[test]
    fn aggregation_serde_keeps_shortcuts() {
        for (text, parsed) in [
            ("\"p50\"", Aggregation::P50),
            ("\"p95\"", Aggregation::P95),
            ("\"p99\"", Aggregation::P99),
        ] {
            assert_eq!(serde_json::from_str::<Aggregation>(text).unwrap(), parsed);
            assert_eq!(serde_json::to_string(&parsed).unwrap(), text);
        }
        let any: Aggregation = serde_json::from_str("{\"quantile\":0.75}").unwrap();
        assert_eq!(
            any,
            Aggregation::Quantile(Quantile::try_from(0.75).unwrap())
        );
        let err = serde_json::from_str::<Aggregation>("{\"quantile\":1.5}").unwrap_err();
        assert!(err.to_string().contains(QUANTILE_RANGE), "{err}");
    }

    #[test]
    fn missing_quantile_names_the_ones_present() {
        let mut a = summary_agg(Aggregation::P95, &query(Aggregation::P95));
        let err = a
            .point(1, 0, 105, 0, summary(1, 1.0, &[(0.5, 1.0), (0.99, 2.0)]))
            .unwrap_err();
        assert!(matches!(err, QueryError::MissingQuantile { .. }));
        assert_eq!(
            err.to_string(),
            "summary has no 0.95 quantile, it has 0.5, 0.99"
        );
        let err = a.point(1, 0, 106, 0, summary(1, 1.0, &[])).unwrap_err();
        assert_eq!(err.to_string(), "summary has no 0.95 quantile, it has none");
    }

    #[test]
    fn non_finite_summary_quantile_is_skipped() {
        let mut a = summary_agg(Aggregation::P50, &query(Aggregation::P50));
        put(&mut a, 1, 105, quantile_summary(f64::NAN, 0.0, 0.0));
        put(&mut a, 1, 115, quantile_summary(f64::INFINITY, 0.0, 0.0));
        put(&mut a, 1, 125, quantile_summary(4.0, 0.0, 0.0));
        assert_eq!(values(&a.finish()), vec![vec![None, None, Some(4.0)]]);
    }

    #[test]
    fn summary_cannot_mix_with_other_kinds() {
        let hist = MetricKind::Histogram {
            temporality: Temporality::Cumulative,
        };
        for (aggregation, first, second) in [
            (Aggregation::Avg, SUMMARY, GAUGE),
            (Aggregation::Avg, GAUGE, SUMMARY),
            (Aggregation::P50, SUMMARY, hist),
            (Aggregation::P50, hist, SUMMARY),
        ] {
            let mut a = agg(&query(aggregation));
            assert!(a.series(1, first, &[], &[]).unwrap());
            let err = a.series(2, second, &[], &[]).unwrap_err();
            assert!(err.to_string().contains("mixes summaries"));
        }
    }

    #[test]
    fn filtered_out_summary_does_not_mix() {
        let q = MetricQuery {
            attributes: vec![("host".into(), s("a"))],
            ..query(Aggregation::Avg)
        };
        let mut a = agg(&q);
        assert!(a.series(1, GAUGE, &[], &[kv("host", s("a"))]).unwrap());
        assert!(!a.series(2, SUMMARY, &[], &[kv("host", s("b"))]).unwrap());
    }

    #[test]
    fn summary_avg_is_change_in_sum_over_change_in_count() {
        let mut a = summary_agg(Aggregation::Avg, &query(Aggregation::Avg));
        put(&mut a, 1, 101, summary(2, 10.0, &[]));
        put(&mut a, 1, 105, summary(4, 30.0, &[]));
        put(&mut a, 1, 115, summary(4, 30.0, &[]));
        put(&mut a, 1, 125, summary(8, 50.0, &[]));
        assert_eq!(values(&a.finish()), vec![vec![Some(10.0), None, Some(5.0)]]);
    }

    #[test]
    fn summary_avg_leaves_out_a_non_finite_sum() {
        let mut a = summary_agg(Aggregation::Avg, &query(Aggregation::Avg));
        put(&mut a, 1, 101, summary(2, 10.0, &[]));
        put(&mut a, 1, 105, summary(3, f64::NAN, &[]));
        put(&mut a, 1, 115, summary(4, 14.0, &[]));
        assert_eq!(values(&a.finish()), vec![vec![None, Some(2.0), None]]);
    }

    #[test]
    fn summary_rate_is_change_in_count_per_second() {
        let mut a = summary_agg(Aggregation::Rate, &rate_query());
        rate_put(&mut a, 1, 1, 101, summary(10, 0.0, &[]));
        rate_put(&mut a, 1, 1, 105, summary(60, 0.0, &[]));
        rate_put(&mut a, 1, 1, 115, summary(60, 0.0, &[]));
        rate_put(&mut a, 1, 1, 125, summary(80, 0.0, &[]));
        assert_eq!(rate_of(a), vec![Some(5.0), Some(0.0), Some(2.0)]);
    }

    #[test]
    fn summary_rate_credits_the_new_count_on_a_reset() {
        let mut a = summary_agg(Aggregation::Rate, &rate_query());
        rate_put(&mut a, 1, 1, 101, summary(100, 0.0, &[]));
        rate_put(&mut a, 1, 1, 105, summary(10, 0.0, &[]));
        rate_put(&mut a, 1, 2, 115, summary(30, 0.0, &[]));
        assert_eq!(rate_of(a), vec![Some(1.0), Some(3.0), None]);
    }

    #[test]
    fn summary_rate_uses_the_real_width_of_a_short_last_step() {
        let q = MetricQuery {
            end_unix_nano: 125 * SEC,
            ..rate_query()
        };
        let mut a = summary_agg(Aggregation::Rate, &q);
        rate_put(&mut a, 1, 1, 115, summary(0, 0.0, &[]));
        rate_put(&mut a, 1, 1, 124, summary(10, 0.0, &[]));
        assert_eq!(rate_of(a), vec![None, None, Some(2.0)]);
    }

    #[test]
    fn summary_baseline_before_the_range_seeds_the_first_step() {
        let mut a = summary_agg(Aggregation::Rate, &rate_query());
        rate_put(&mut a, 1, 1, 95, summary(100, 0.0, &[]));
        rate_put(&mut a, 1, 1, 105, summary(150, 0.0, &[]));
        assert_eq!(rate_of(a), vec![Some(5.0), None, None]);
    }

    #[test]
    fn unusable_summary_baseline_leaves_the_series_unseeded() {
        let mut a = summary_agg(Aggregation::Rate, &rate_query());
        a.point(1, 1, 95 * SEC, 1, summary(999, 0.0, &[])).unwrap();
        assert!(!a.has_baseline(1));
        rate_put(&mut a, 1, 1, 90, summary(100, 0.0, &[]));
        assert!(a.has_baseline(1));
        rate_put(&mut a, 1, 1, 105, summary(150, 0.0, &[]));
        assert_eq!(rate_of(a), vec![Some(5.0), None, None]);
    }

    #[test]
    fn baseline_series_includes_summaries_for_rate_and_avg_only() {
        for (aggregation, expected) in [
            (Aggregation::Rate, vec![1]),
            (Aggregation::Avg, vec![1]),
            (Aggregation::P95, Vec::new()),
        ] {
            let a = summary_agg(aggregation, &query(aggregation));
            assert_eq!(a.baseline_series(), expected);
        }
    }
}
