use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde_json::{Value, json};
use tinyobserve_telemetry::{AnyValue, KeyValue, LogStore, MetricStore, Search};

use crate::{Alert, AlertStore, Change, Config, Error, Monitor, MonitorQuery, State};

const NANOS: u64 = 1_000_000_000;
const FORGET_AFTER: u64 = 7 * 24 * 3600 * NANOS;

#[derive(Clone, Copy)]
struct Group {
    state: State,
    streak: u32,
    since: u64,
}

struct Tracked {
    monitor: Monitor,
    last_eval: Option<u64>,
    last_step_end: Option<u64>,
    first_seen: u64,
}

struct Evaluation {
    step_end: u64,
    groups: Vec<(String, Group)>,
    changes: Vec<Change>,
    forgotten: Vec<String>,
}

/// Outcome of one `Evaluator::tick`.
#[derive(Debug, Default)]
pub struct Ticked {
    /// State changes recorded during the tick.
    pub changes: Vec<Change>,
    /// Monitor names with the error that stopped them.
    pub failures: Vec<(String, Error)>,
}

/// Evaluates monitors against metrics and logs on each tick and records alert state changes.
pub struct Evaluator<M, A> {
    search: Search<M>,
    alerts: A,
    tracked: HashMap<String, Tracked>,
    groups: HashMap<String, HashMap<String, Group>>,
}

impl<M: MetricStore + LogStore, A: AlertStore> Evaluator<M, A> {
    /// Loads the stored alerts so evaluation resumes from the saved states.
    pub async fn start(metrics: M, alerts: A) -> Result<Self, Error> {
        let mut groups: HashMap<String, HashMap<String, Group>> = HashMap::new();
        for Alert {
            monitor,
            group,
            state,
            since_unix_nano,
            ..
        } in alerts.alerts().await?
        {
            groups.entry(monitor).or_default().insert(
                group,
                Group {
                    state,
                    streak: 0,
                    since: since_unix_nano,
                },
            );
        }
        Ok(Self {
            search: Search::new(metrics),
            alerts,
            tracked: HashMap::new(),
            groups,
        })
    }

    /// Applies the config, then evaluates each monitor that is due. Errors are collected per monitor in `failures`.
    pub async fn tick(&mut self, config: &Config, now_unix_nano: u64) -> Ticked {
        let mut out = Ticked::default();
        let wanted: HashSet<&str> = config.monitors.iter().map(|m| m.name.as_str()).collect();
        let gone: HashSet<String> = self
            .tracked
            .keys()
            .chain(self.groups.keys())
            .filter(|name| !wanted.contains(name.as_str()))
            .cloned()
            .collect();
        for name in gone {
            match self.alerts.forget(name.clone()).await {
                Ok(()) => {
                    self.tracked.remove(&name);
                    self.groups.remove(&name);
                }
                Err(e) => out.failures.push((name, e)),
            }
        }
        for monitor in &config.monitors {
            let result = match self.apply_definition(monitor, now_unix_nano).await {
                Ok(()) => {
                    self.evaluate_if_due(monitor, now_unix_nano, &mut out.changes)
                        .await
                }
                Err(e) => Err(e),
            };
            if let Err(e) = result {
                out.failures.push((monitor.name.clone(), e));
            }
        }
        out
    }

    async fn apply_definition(&mut self, monitor: &Monitor, now: u64) -> Result<(), Error> {
        let mut first_seen = now;
        match self.tracked.get(&monitor.name) {
            Some(t) if t.monitor == *monitor => return Ok(()),
            Some(t) if t.monitor.query != monitor.query => {
                self.alerts.forget(monitor.name.clone()).await?;
                self.groups.remove(&monitor.name);
            }
            other => {
                if let Some(t) = other {
                    first_seen = t.first_seen;
                }
                for group in self
                    .groups
                    .entry(monitor.name.clone())
                    .or_default()
                    .values_mut()
                {
                    group.streak = 0;
                }
            }
        }
        self.tracked.insert(
            monitor.name.clone(),
            Tracked {
                monitor: monitor.clone(),
                last_eval: None,
                last_step_end: None,
                first_seen,
            },
        );
        Ok(())
    }

    async fn evaluate_if_due(
        &mut self,
        monitor: &Monitor,
        now: u64,
        changes: &mut Vec<Change>,
    ) -> Result<(), Error> {
        let Some(tracked) = self.tracked.get_mut(&monitor.name) else {
            return Ok(());
        };
        let interval = monitor.interval_secs.saturating_mul(NANOS);
        if !tracked
            .last_eval
            .is_none_or(|last| now < last || now - last >= interval)
        {
            return Ok(());
        }
        tracked.last_eval = Some(now);
        let (last_step_end, started) = (tracked.last_step_end, tracked.first_seen);
        let Some(done) = self.evaluate(monitor, now, started, last_step_end).await? else {
            return Ok(());
        };
        if !done.forgotten.is_empty() {
            self.alerts
                .forget_alerts(monitor.name.clone(), done.forgotten.clone())
                .await?;
        }
        if !done.changes.is_empty() {
            self.alerts.record(done.changes.clone()).await?;
        }
        let groups = self.groups.entry(monitor.name.clone()).or_default();
        for group in groups.values_mut() {
            group.streak = 0;
        }
        groups.extend(done.groups);
        for key in &done.forgotten {
            groups.remove(key);
        }
        if let Some(tracked) = self.tracked.get_mut(&monitor.name) {
            tracked.last_step_end = Some(done.step_end);
        }
        changes.extend(done.changes);
        Ok(())
    }

    /// Reads the last complete Step; `None` when it was already evaluated.
    async fn evaluate(
        &self,
        monitor: &Monitor,
        now: u64,
        started: u64,
        last_step_end: Option<u64>,
    ) -> Result<Option<Evaluation>, Error> {
        let step = monitor.query.step_secs().saturating_mul(NANOS);
        let Some(end) = now.checked_div(step).map(|n| n * step) else {
            return Ok(None);
        };
        let Some(start) = end.checked_sub(step) else {
            return Ok(None);
        };
        if last_step_end == Some(end) {
            return Ok(None);
        }
        let known = self.groups.get(&monitor.name);
        let mut done = Evaluation {
            step_end: end,
            groups: Vec::new(),
            changes: Vec::new(),
            forgotten: Vec::new(),
        };
        let mut seen = HashSet::new();
        let query = match &monitor.query {
            MonitorQuery::Metrics(query) => query,
            MonitorQuery::Logs(query) => {
                let counts = self
                    .search
                    .log_counts(query.to_log_count_query(start, end))
                    .await?;
                for count in counts {
                    let key = group_key(&count.labels);
                    let value = count.count as f64;
                    seen.insert(key.clone());
                    judge(monitor, known, key, &count.labels, value, now, &mut done);
                }
                // A log group without lines counts 0 and stays tracked.
                let mut absent: BTreeSet<String> = known
                    .into_iter()
                    .flatten()
                    .map(|(key, _)| key.clone())
                    .filter(|key| !seen.contains(key))
                    .collect();
                if query.by.is_empty() && !seen.contains("{}") {
                    absent.insert("{}".into());
                }
                for key in absent {
                    let labels = labels_of(&key);
                    judge(monitor, known, key, &labels, 0.0, now, &mut done);
                }
                return Ok(Some(done));
            }
        };
        let result = self
            .search
            .metrics(query.to_metric_query(start, end))
            .await?;
        for group in result.groups {
            let Some(value) = group.values.first().copied().flatten() else {
                continue;
            };
            let key = group_key(&group.labels);
            seen.insert(key.clone());
            judge(monitor, known, key, &group.labels, value, now, &mut done);
        }
        if start >= started && monitor.no_data {
            self.judge_no_data(monitor, now, &seen, &mut done);
        }
        Ok(Some(done))
    }
}

/// Judges one group against the condition and records its new state in `done`.
fn judge(
    monitor: &Monitor,
    known: Option<&HashMap<String, Group>>,
    key: String,
    labels: &[(String, Option<AnyValue>)],
    value: f64,
    now: u64,
    done: &mut Evaluation,
) {
    let prev = known.and_then(|k| k.get(&key)).copied();
    let (state, streak) = prev.map_or((State::Ok, 0), |p| (p.state, p.streak));
    let (next, streak) = if monitor.condition.holds(value) {
        let streak = streak.saturating_add(1);
        let fires = state == State::Firing || streak >= monitor.for_evaluations;
        (if fires { State::Firing } else { State::Ok }, streak)
    } else {
        (State::Ok, 0)
    };
    let changed = prev.is_none() || next != state;
    if changed {
        done.changes.push(Change {
            monitor: monitor.name.clone(),
            group: key.clone(),
            from: prev.map(|p| p.state),
            to: next,
            at_unix_nano: now,
            connectors: unique_connectors(monitor),
            labels: display_labels(labels),
        });
    }
    done.groups.push((
        key,
        Group {
            state: next,
            streak,
            since: if changed {
                now
            } else {
                prev.map_or(now, |p| p.since)
            },
        },
    ));
}

impl<M: MetricStore, A: AlertStore> Evaluator<M, A> {
    /// Moves the groups without a value to `no_data`, and drops the grouped ones kept there too long.
    fn judge_no_data(
        &self,
        monitor: &Monitor,
        now: u64,
        seen: &HashSet<String>,
        done: &mut Evaluation,
    ) {
        let known = self.groups.get(&monitor.name);
        let grouped = !monitor.query.by().is_empty();
        let mut absent: BTreeSet<String> = known
            .into_iter()
            .flatten()
            .map(|(key, _)| key.clone())
            .filter(|key| !seen.contains(key))
            .collect();
        if !grouped && !seen.contains("{}") {
            absent.insert("{}".into());
        }
        for key in absent {
            let prev = known.and_then(|k| k.get(&key)).copied();
            if let Some(Group {
                state: State::NoData,
                since,
                ..
            }) = prev
            {
                if grouped && now.saturating_sub(since) >= FORGET_AFTER {
                    done.forgotten.push(key);
                }
                continue;
            }
            done.changes.push(Change {
                monitor: monitor.name.clone(),
                group: key.clone(),
                from: prev.map(|p| p.state),
                to: State::NoData,
                at_unix_nano: now,
                connectors: unique_connectors(monitor),
                labels: display_labels(&labels_of(&key)),
            });
            done.groups.push((
                key,
                Group {
                    state: State::NoData,
                    streak: 0,
                    since: now,
                },
            ));
        }
    }
}

fn unique_connectors(monitor: &Monitor) -> Vec<String> {
    let mut seen = HashSet::new();
    monitor
        .connectors
        .iter()
        .filter(|name| seen.insert(name.as_str()))
        .cloned()
        .collect()
}

/// `host=a, zone=eu` sorted by key. Control characters are stripped because it goes in an HTTP header.
fn display_labels(labels: &[(String, Option<AnyValue>)]) -> String {
    let sorted: BTreeMap<&str, String> = labels
        .iter()
        .map(|(key, value)| {
            let text = value
                .as_ref()
                .map_or_else(|| "(none)".to_string(), label_text);
            (key.as_str(), text)
        })
        .collect();
    sorted
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(", ")
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

/// Text of one label value, shared by the display string and the structured group labels.
pub(crate) fn label_text(value: &AnyValue) -> String {
    match value {
        AnyValue::String(s) => s.clone(),
        AnyValue::Int(i) => i.to_string(),
        AnyValue::Double(d) => d.to_string(),
        AnyValue::Bool(b) => b.to_string(),
        other => format!("{other:?}"),
    }
}

/// Type-tagged canonical JSON of the `by` labels, a storage identity and not a display format.
fn group_key(labels: &[(String, Option<AnyValue>)]) -> String {
    let map: BTreeMap<&str, Value> = labels
        .iter()
        .map(|(key, value)| (key.as_str(), tag(value.as_ref())))
        .collect();
    json!(map).to_string()
}

fn tag(value: Option<&AnyValue>) -> Value {
    match value {
        None => Value::Null,
        Some(AnyValue::Empty) => json!({"empty": null}),
        Some(AnyValue::String(s)) => json!({"s": s}),
        Some(AnyValue::Bytes(b)) => {
            json!({"b": b.iter().map(|byte| format!("{byte:02x}")).collect::<String>()})
        }
        Some(AnyValue::Int(i)) => json!({"i": i}),
        Some(AnyValue::Double(d)) => json!({"d": format!("{:x}", d.to_bits())}),
        Some(AnyValue::Bool(b)) => json!({"bool": b}),
        Some(AnyValue::Array(items)) => {
            json!({"a": items.iter().map(|v| tag(Some(v))).collect::<Vec<_>>()})
        }
        Some(AnyValue::KeyValueList(pairs)) => {
            json!({"kv": pairs.iter().map(|kv| json!([kv.key, tag(kv.value.as_ref())])).collect::<Vec<_>>()})
        }
    }
}

/// Inverse of `group_key`. An unparsable key gives no labels.
pub(crate) fn labels_of(key: &str) -> Vec<(String, Option<AnyValue>)> {
    let Ok(Value::Object(map)) = serde_json::from_str(key) else {
        return Vec::new();
    };
    map.iter()
        .map(|(name, value)| Some((name.clone(), untag(value)?)))
        .collect::<Option<_>>()
        .unwrap_or_default()
}

#[allow(clippy::option_option)] // None: untaggable, Some(None): JSON null
fn untag(value: &Value) -> Option<Option<AnyValue>> {
    if value.is_null() {
        return Some(None);
    }
    let (kind, inner) = value.as_object()?.iter().next()?;
    Some(Some(match kind.as_str() {
        "empty" => AnyValue::Empty,
        "s" => AnyValue::String(inner.as_str()?.into()),
        "i" => AnyValue::Int(inner.as_i64()?),
        "d" => AnyValue::Double(f64::from_bits(
            u64::from_str_radix(inner.as_str()?, 16).ok()?,
        )),
        "bool" => AnyValue::Bool(inner.as_bool()?),
        "b" => {
            let hex = inner.as_str()?;
            let bytes = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok());
            AnyValue::Bytes(bytes.collect::<Option<_>>()?)
        }
        "a" => AnyValue::Array(
            inner
                .as_array()?
                .iter()
                .map(|item| untag(item)?)
                .collect::<Option<_>>()?,
        ),
        "kv" => AnyValue::KeyValueList(
            inner
                .as_array()?
                .iter()
                .map(|pair| {
                    let [name, value] = pair.as_array()?.as_slice() else {
                        return None;
                    };
                    Some(KeyValue {
                        key: name.as_str()?.into(),
                        value: untag(value)?,
                    })
                })
                .collect::<Option<_>>()?,
        ),
        _ => return None,
    }))
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll, Waker};

    use tinyobserve_telemetry::{
        Aggregation, Cursor, LogCount, LogCountQuery, LogRecord, MetricGroup, MetricName,
        MetricQuery, MetricResult, MetricTags, Page, Point, Query, QueryError, Severity,
    };

    use super::*;
    use crate::{Comparison, Condition, LogMonitorQuery, MetricMonitorQuery};

    const S: u64 = NANOS;

    #[derive(Clone, Default)]
    struct Metrics {
        queries: Arc<Mutex<Vec<MetricQuery>>>,
        groups: Arc<Mutex<Vec<MetricGroup>>>,
        counts: Arc<Mutex<Vec<LogCount>>>,
        count_queries: Arc<Mutex<Vec<LogCountQuery>>>,
        fail: Arc<AtomicBool>,
    }

    impl LogStore for Metrics {
        fn append(
            &self,
            _: Vec<LogRecord>,
        ) -> impl Future<Output = Result<(), tinyobserve_telemetry::Error>> + Send {
            std::future::ready(Ok(()))
        }

        fn scan(
            &self,
            _: Query,
            _: usize,
            _: Option<Cursor>,
        ) -> impl Future<Output = Result<Page, QueryError>> + Send {
            std::future::ready(Ok(Page {
                records: Vec::new(),
                cursors: Vec::new(),
                next: None,
            }))
        }

        fn count(
            &self,
            query: LogCountQuery,
        ) -> impl Future<Output = Result<Vec<LogCount>, QueryError>> + Send {
            self.count_queries.lock().unwrap().push(query);
            std::future::ready(if self.fail.load(Ordering::SeqCst) {
                Err(QueryError::StorageUnavailable)
            } else {
                Ok(self.counts.lock().unwrap().clone())
            })
        }
    }

    impl MetricStore for Metrics {
        fn append(
            &self,
            _: Vec<Point>,
        ) -> impl Future<Output = Result<(), tinyobserve_telemetry::Error>> + Send {
            std::future::ready(Ok(()))
        }

        fn aggregate(
            &self,
            query: MetricQuery,
        ) -> impl Future<Output = Result<MetricResult, QueryError>> + Send {
            self.queries.lock().unwrap().push(query);
            std::future::ready(if self.fail.load(Ordering::SeqCst) {
                Err(QueryError::StorageUnavailable)
            } else {
                Ok(MetricResult {
                    timestamps_unix_nano: Vec::new(),
                    groups: self.groups.lock().unwrap().clone(),
                })
            })
        }

        fn names(
            &self,
            _: u64,
            _: u64,
            _: usize,
        ) -> impl Future<Output = Result<Vec<MetricName>, QueryError>> + Send {
            std::future::ready(Ok(Vec::new()))
        }

        fn tags(
            &self,
            _: String,
            _: u64,
            _: u64,
        ) -> impl Future<Output = Result<MetricTags, QueryError>> + Send {
            std::future::ready(Ok(MetricTags::default()))
        }
    }

    type ForgottenGroups = (String, Vec<String>);

    #[derive(Clone, Default)]
    struct Alerts {
        stored: Arc<Mutex<Vec<Alert>>>,
        recorded: Arc<Mutex<Vec<Change>>>,
        forgotten: Arc<Mutex<Vec<String>>>,
        forgotten_groups: Arc<Mutex<Vec<ForgottenGroups>>>,
        fail: Arc<AtomicBool>,
    }

    impl AlertStore for Alerts {
        fn alerts(&self) -> impl Future<Output = Result<Vec<Alert>, Error>> + Send {
            std::future::ready(Ok(self.stored.lock().unwrap().clone()))
        }

        fn record(&self, changes: Vec<Change>) -> impl Future<Output = Result<(), Error>> + Send {
            std::future::ready(if self.fail.load(Ordering::SeqCst) {
                Err(Error::Store("down".into()))
            } else {
                self.recorded.lock().unwrap().extend(changes);
                Ok(())
            })
        }

        fn forget(&self, monitor: String) -> impl Future<Output = Result<(), Error>> + Send {
            self.forgotten.lock().unwrap().push(monitor);
            std::future::ready(Ok(()))
        }

        fn forget_alerts(
            &self,
            monitor: String,
            groups: Vec<String>,
        ) -> impl Future<Output = Result<(), Error>> + Send {
            std::future::ready(if self.fail.load(Ordering::SeqCst) {
                Err(Error::Store("down".into()))
            } else {
                self.forgotten_groups
                    .lock()
                    .unwrap()
                    .push((monitor, groups));
                Ok(())
            })
        }
    }

    type Ev = Evaluator<Metrics, Alerts>;

    fn poll_ready<T>(future: impl Future<Output = T>) -> T {
        let mut future = std::pin::pin!(future);
        let Poll::Ready(result) = future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        else {
            panic!("future did not finish in one poll");
        };
        result
    }

    fn monitor(for_evaluations: u32) -> Monitor {
        Monitor {
            name: "hot".into(),
            query: MonitorQuery::Metrics(MetricMonitorQuery {
                metric: "temp".into(),
                attributes: Vec::new(),
                by: vec!["host".into()],
                aggregation: Aggregation::Max,
                step_secs: 60,
            }),
            condition: Condition {
                comparison: Comparison::Gt,
                threshold: 50.0,
            },
            interval_secs: 10,
            for_evaluations,
            no_data: true,
            connectors: Vec::new(),
        }
    }

    fn metric_of(m: &Monitor) -> &MetricMonitorQuery {
        let MonitorQuery::Metrics(q) = &m.query else {
            panic!("not a metrics query");
        };
        q
    }

    fn metric_mut(m: &mut Monitor) -> &mut MetricMonitorQuery {
        let MonitorQuery::Metrics(q) = &mut m.query else {
            panic!("not a metrics query");
        };
        q
    }

    fn log_mut(m: &mut Monitor) -> &mut LogMonitorQuery {
        let MonitorQuery::Logs(q) = &mut m.query else {
            panic!("not a logs query");
        };
        q
    }

    fn config(monitors: Vec<Monitor>) -> Config {
        Config {
            monitors,
            connectors: Vec::new(),
        }
    }

    fn labels(host: &str) -> Vec<(String, Option<AnyValue>)> {
        vec![("host".into(), Some(AnyValue::String(host.into())))]
    }

    fn key(host: &str) -> String {
        group_key(&labels(host))
    }

    fn group(host: &str, value: f64) -> MetricGroup {
        MetricGroup {
            labels: labels(host),
            values: vec![Some(value)],
        }
    }

    fn start(alerts: Alerts) -> (Ev, Metrics, Alerts) {
        let metrics = Metrics::default();
        let ev = poll_ready(Evaluator::start(metrics.clone(), alerts.clone())).unwrap();
        (ev, metrics, alerts)
    }

    fn tick(ev: &mut Ev, config: &Config, now: u64) -> Ticked {
        poll_ready(ev.tick(config, now))
    }

    fn change(host: &str, from: Option<State>, to: State, at: u64) -> Change {
        Change {
            monitor: "hot".into(),
            group: key(host),
            from,
            to,
            at_unix_nano: at,
            connectors: Vec::new(),
            labels: format!("host={host}"),
        }
    }

    #[test]
    fn labels_are_sorted_and_printable() {
        let s = |v: &str| Some(AnyValue::String(v.into()));
        assert_eq!(display_labels(&[]), "");
        let labels = vec![
            ("zone".to_string(), s("eu")),
            ("host".to_string(), s("a\r\nb")),
            ("gone".to_string(), None),
            ("n".to_string(), Some(AnyValue::Int(3))),
            ("d".to_string(), Some(AnyValue::Double(1.5))),
        ];
        assert_eq!(
            display_labels(&labels),
            "d=1.5, gone=(none), host=ab, n=3, zone=eu"
        );
    }

    #[test]
    fn repeated_connector_names_yield_one_entry() {
        let (mut ev, metrics, _) = start(Alerts::default());
        *metrics.groups.lock().unwrap() = vec![group("a", 90.0)];
        let mut m = monitor(1);
        m.connectors = vec!["x".into(), "y".into(), "x".into()];
        let ticked = tick(&mut ev, &config(vec![m]), 125 * S);
        assert_eq!(ticked.changes[0].connectors, ["x", "y"]);
    }

    #[test]
    fn queries_the_last_complete_step() {
        let (mut ev, metrics, _) = start(Alerts::default());
        let m = monitor(1);
        tick(&mut ev, &config(vec![m.clone()]), 125 * S);
        assert_eq!(
            *metrics.queries.lock().unwrap(),
            [metric_of(&m).to_metric_query(60 * S, 120 * S)]
        );
    }

    #[test]
    fn only_the_matching_group_fires() {
        let (mut ev, metrics, alerts) = start(Alerts::default());
        *metrics.groups.lock().unwrap() = vec![group("a", 90.0), group("b", 10.0)];
        let ticked = tick(&mut ev, &config(vec![monitor(1)]), 125 * S);
        let expected = vec![
            change("a", None, State::Firing, 125 * S),
            change("b", None, State::Ok, 125 * S),
        ];
        assert_eq!(ticked.changes, expected);
        assert_eq!(*alerts.recorded.lock().unwrap(), expected);
        assert!(ticked.failures.is_empty());
    }

    #[test]
    fn for_counts_distinct_steps_and_a_false_step_resets() {
        let (mut ev, metrics, alerts) = start(Alerts::default());
        let cfg = config(vec![monitor(3)]);
        for now in [125, 135, 145, 185, 245, 305, 365, 425] {
            *metrics.groups.lock().unwrap() =
                vec![group("a", if now == 245 { 10.0 } else { 90.0 })];
            tick(&mut ev, &cfg, now * S);
        }
        assert_eq!(metrics.queries.lock().unwrap().len(), 6);
        let firing: Vec<_> = alerts
            .recorded
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.to == State::Firing)
            .cloned()
            .collect();
        assert_eq!(
            firing,
            [change("a", Some(State::Ok), State::Firing, 425 * S)]
        );
    }

    #[test]
    fn a_firing_alert_recovers_once_on_the_first_false_step() {
        let alerts = Alerts::default();
        alerts.stored.lock().unwrap().push(Alert {
            monitor: "hot".into(),
            group: key("a"),
            state: State::Firing,
            since_unix_nano: 1,
            notification_failed: false,
        });
        let (mut ev, metrics, alerts) = start(alerts);
        let cfg = config(vec![monitor(1)]);
        *metrics.groups.lock().unwrap() = vec![group("a", 90.0)];
        tick(&mut ev, &cfg, 125 * S);
        assert!(alerts.recorded.lock().unwrap().is_empty());
        *metrics.groups.lock().unwrap() = vec![group("a", 10.0)];
        tick(&mut ev, &cfg, 185 * S);
        tick(&mut ev, &cfg, 245 * S);
        assert_eq!(
            *alerts.recorded.lock().unwrap(),
            [change("a", Some(State::Firing), State::Ok, 185 * S)]
        );
    }

    #[test]
    fn schedules_by_interval_and_by_step() {
        let (mut ev, metrics, _) = start(Alerts::default());
        let cfg = config(vec![monitor(1)]);
        let queries = || metrics.queries.lock().unwrap().len();
        tick(&mut ev, &cfg, 125 * S);
        tick(&mut ev, &cfg, 130 * S);
        tick(&mut ev, &cfg, 135 * S);
        assert_eq!(queries(), 1);
        tick(&mut ev, &cfg, 185 * S);
        assert_eq!(queries(), 2);
        tick(&mut ev, &cfg, 65 * S);
        assert_eq!(queries(), 3);
    }

    #[test]
    fn a_removed_monitor_is_forgotten_once() {
        let (mut ev, _, alerts) = start(Alerts::default());
        tick(&mut ev, &config(vec![monitor(1)]), 125 * S);
        tick(&mut ev, &config(Vec::new()), 135 * S);
        tick(&mut ev, &config(Vec::new()), 145 * S);
        assert_eq!(*alerts.forgotten.lock().unwrap(), ["hot"]);
    }

    #[test]
    fn a_failed_record_leaves_memory_untouched_and_is_retried() {
        let (mut ev, metrics, alerts) = start(Alerts::default());
        let cfg = config(vec![monitor(1)]);
        *metrics.groups.lock().unwrap() = vec![group("a", 90.0)];
        alerts.fail.store(true, Ordering::SeqCst);
        let ticked = tick(&mut ev, &cfg, 125 * S);
        assert!(ticked.changes.is_empty());
        assert!(matches!(ticked.failures[..], [(_, Error::Store(_))]));
        alerts.fail.store(false, Ordering::SeqCst);
        let ticked = tick(&mut ev, &cfg, 135 * S);
        assert_eq!(ticked.changes, [change("a", None, State::Firing, 135 * S)]);
        assert_eq!(alerts.recorded.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_failed_query_is_retried_on_the_same_step() {
        let (mut ev, metrics, alerts) = start(Alerts::default());
        let cfg = config(vec![monitor(1)]);
        *metrics.groups.lock().unwrap() = vec![group("a", 90.0)];
        metrics.fail.store(true, Ordering::SeqCst);
        let ticked = tick(&mut ev, &cfg, 125 * S);
        assert!(matches!(ticked.failures[..], [(_, Error::Query(_))]));
        metrics.fail.store(false, Ordering::SeqCst);
        tick(&mut ev, &cfg, 135 * S);
        assert_eq!(metrics.queries.lock().unwrap().len(), 2);
        assert_eq!(alerts.recorded.lock().unwrap().len(), 1);
    }

    #[test]
    fn an_absent_group_keeps_its_state_without_no_data() {
        let (mut ev, metrics, alerts) = start(Alerts::default());
        let mut m = monitor(1);
        m.no_data = false;
        let cfg = config(vec![m]);
        *metrics.groups.lock().unwrap() = vec![group("a", 90.0)];
        tick(&mut ev, &cfg, 125 * S);
        *metrics.groups.lock().unwrap() = Vec::new();
        tick(&mut ev, &cfg, 245 * S);
        tick(&mut ev, &cfg, 305 * S);
        assert_eq!(alerts.recorded.lock().unwrap().len(), 1);
        *metrics.groups.lock().unwrap() = vec![group("a", 10.0)];
        tick(&mut ev, &cfg, 365 * S);
        assert_eq!(
            alerts.recorded.lock().unwrap()[1],
            change("a", Some(State::Firing), State::Ok, 365 * S)
        );
    }

    #[test]
    fn group_keys_keep_value_types_apart() {
        let key_of = |v: Option<AnyValue>| group_key(&[("k".into(), v)]);
        let keys: HashSet<String> = [
            None,
            Some(AnyValue::Empty),
            Some(AnyValue::String("1".into())),
            Some(AnyValue::Int(1)),
            Some(AnyValue::Double(1.0)),
            Some(AnyValue::Double(f64::NAN)),
            Some(AnyValue::Bool(true)),
            Some(AnyValue::Bytes(vec![1])),
        ]
        .into_iter()
        .map(key_of)
        .collect();
        assert_eq!(keys.len(), 8);
        let a = ("a".to_string(), Some(AnyValue::Int(1)));
        let b = ("b".to_string(), None);
        assert_eq!(group_key(&[b.clone(), a.clone()]), group_key(&[a, b]));
        assert_eq!(group_key(&[]), "{}");
        assert_eq!(key("a"), r#"{"host":{"s":"a"}}"#);
    }

    #[test]
    fn a_query_change_forgets_alerts_but_a_condition_change_keeps_them() {
        let (mut ev, metrics, alerts) = start(Alerts::default());
        *metrics.groups.lock().unwrap() = vec![group("a", 90.0)];
        let mut m = monitor(2);
        tick(&mut ev, &config(vec![m.clone()]), 125 * S);
        m.condition.threshold = 60.0;
        tick(&mut ev, &config(vec![m.clone()]), 185 * S);
        assert!(alerts.forgotten.lock().unwrap().is_empty());
        assert!(
            alerts
                .recorded
                .lock()
                .unwrap()
                .iter()
                .all(|c| c.to == State::Ok)
        );
        tick(&mut ev, &config(vec![m.clone()]), 245 * S);
        assert_eq!(
            alerts.recorded.lock().unwrap().last().unwrap().to,
            State::Firing
        );

        metric_mut(&mut m).by = vec!["host".into(), "zone".into()];
        tick(&mut ev, &config(vec![m]), 305 * S);
        assert_eq!(*alerts.forgotten.lock().unwrap(), ["hot"]);
    }

    #[test]
    fn a_firing_alert_survives_a_condition_change_and_a_query_change_forgets_it() {
        let stored = Alerts::default();
        stored.stored.lock().unwrap().push(Alert {
            monitor: "hot".into(),
            group: key("a"),
            state: State::Firing,
            since_unix_nano: 1,
            notification_failed: false,
        });
        let (mut ev, metrics, alerts) = start(stored);
        *metrics.groups.lock().unwrap() = vec![group("a", 90.0)];
        let mut m = monitor(1);
        m.condition.threshold = 80.0;
        tick(&mut ev, &config(vec![m.clone()]), 125 * S);
        m.condition.threshold = 60.0;
        tick(&mut ev, &config(vec![m.clone()]), 185 * S);
        assert!(alerts.recorded.lock().unwrap().is_empty());
        assert!(alerts.forgotten.lock().unwrap().is_empty());

        metric_mut(&mut m).by = vec!["host".into(), "zone".into()];
        tick(&mut ev, &config(vec![m]), 245 * S);
        assert_eq!(*alerts.forgotten.lock().unwrap(), ["hot"]);
        assert!(
            alerts
                .recorded
                .lock()
                .unwrap()
                .iter()
                .all(|c| c.from.is_none())
        );
    }

    fn stored(state: State, since: u64, group: String) -> Alerts {
        let alerts = Alerts::default();
        alerts.stored.lock().unwrap().push(Alert {
            monitor: "hot".into(),
            group,
            state,
            since_unix_nano: since,
            notification_failed: false,
        });
        alerts
    }

    fn ungrouped() -> Monitor {
        let mut m = monitor(1);
        metric_mut(&mut m).by = Vec::new();
        m
    }

    #[test]
    fn a_vanished_group_goes_no_data_once() {
        let (mut ev, metrics, alerts) = start(Alerts::default());
        let cfg = config(vec![monitor(1)]);
        *metrics.groups.lock().unwrap() = vec![group("a", 10.0)];
        tick(&mut ev, &cfg, 125 * S);
        *metrics.groups.lock().unwrap() = Vec::new();
        let ticked = tick(&mut ev, &cfg, 245 * S);
        assert_eq!(
            ticked.changes,
            [change("a", Some(State::Ok), State::NoData, 245 * S)]
        );
        assert!(tick(&mut ev, &cfg, 305 * S).changes.is_empty());
        assert!(tick(&mut ev, &cfg, 365 * S).changes.is_empty());
        assert_eq!(alerts.recorded.lock().unwrap().len(), 2);
    }

    #[test]
    fn a_step_that_began_before_the_first_tick_is_never_no_data() {
        let (mut ev, _, alerts) = start(stored(State::Ok, 1, key("a")));
        let cfg = config(vec![monitor(1)]);
        tick(&mut ev, &cfg, 125 * S);
        tick(&mut ev, &cfg, 185 * S);
        assert!(alerts.recorded.lock().unwrap().is_empty());
        tick(&mut ev, &cfg, 245 * S);
        assert_eq!(alerts.recorded.lock().unwrap().len(), 1);
    }

    #[test]
    fn an_ungrouped_monitor_without_data_goes_no_data() {
        let (mut ev, _, _) = start(Alerts::default());
        let cfg = config(vec![ungrouped()]);
        tick(&mut ev, &cfg, 125 * S);
        let ticked = tick(&mut ev, &cfg, 245 * S);
        assert_eq!(
            ticked.changes,
            [Change {
                monitor: "hot".into(),
                group: "{}".into(),
                from: None,
                to: State::NoData,
                at_unix_nano: 245 * S,
                connectors: Vec::new(),
                labels: String::new(),
            }]
        );
    }

    #[test]
    fn a_no_data_alert_recovers_when_data_returns() {
        let (mut ev, metrics, _) = start(stored(State::NoData, 1, key("a")));
        *metrics.groups.lock().unwrap() = vec![group("a", 10.0)];
        let ticked = tick(&mut ev, &config(vec![monitor(1)]), 125 * S);
        assert_eq!(
            ticked.changes,
            [change("a", Some(State::NoData), State::Ok, 125 * S)]
        );
        let (mut ev, metrics, _) = start(stored(State::NoData, 1, key("a")));
        *metrics.groups.lock().unwrap() = vec![group("a", 90.0)];
        let ticked = tick(&mut ev, &config(vec![monitor(1)]), 125 * S);
        assert_eq!(
            ticked.changes,
            [change("a", Some(State::NoData), State::Firing, 125 * S)]
        );
    }

    #[test]
    fn a_failing_query_never_means_no_data() {
        let (mut ev, metrics, alerts) = start(stored(State::Ok, 1, key("a")));
        let cfg = config(vec![monitor(1)]);
        tick(&mut ev, &cfg, 125 * S);
        metrics.fail.store(true, Ordering::SeqCst);
        let ticked = tick(&mut ev, &cfg, 245 * S);
        assert!(matches!(ticked.failures[..], [(_, Error::Query(_))]));
        tick(&mut ev, &cfg, 305 * S);
        assert!(alerts.recorded.lock().unwrap().is_empty());
    }

    #[test]
    fn a_stored_no_data_alert_stays_quiet_after_a_restart() {
        let (mut ev, _, alerts) = start(stored(State::NoData, 1, key("a")));
        let cfg = config(vec![monitor(1)]);
        for now in [125, 185, 245, 305] {
            tick(&mut ev, &cfg, now * S);
        }
        assert!(alerts.recorded.lock().unwrap().is_empty());
        assert!(alerts.forgotten_groups.lock().unwrap().is_empty());
    }

    #[test]
    fn a_grouped_no_data_alert_is_forgotten_after_seven_days() {
        let since = 125 * S;
        let (mut ev, _, alerts) = start(stored(State::NoData, since, key("a")));
        let cfg = config(vec![monitor(1)]);
        tick(&mut ev, &cfg, 125 * S);
        tick(&mut ev, &cfg, 245 * S);
        tick(&mut ev, &cfg, since + FORGET_AFTER - 60 * S);
        assert!(alerts.forgotten_groups.lock().unwrap().is_empty());
        tick(&mut ev, &cfg, since + FORGET_AFTER);
        let expected = [("hot".to_string(), vec![key("a")])];
        assert_eq!(*alerts.forgotten_groups.lock().unwrap(), expected);
        tick(&mut ev, &cfg, since + FORGET_AFTER + 60 * S);
        assert_eq!(alerts.forgotten_groups.lock().unwrap().len(), 1);
        assert!(alerts.recorded.lock().unwrap().is_empty());

        let (mut ev, _, alerts) = start(stored(State::NoData, since, key("a")));
        tick(&mut ev, &cfg, since + FORGET_AFTER + 10 * S);
        assert!(alerts.forgotten_groups.lock().unwrap().is_empty());
        tick(&mut ev, &cfg, since + FORGET_AFTER + 120 * S);
        assert_eq!(*alerts.forgotten_groups.lock().unwrap(), expected);
    }

    #[test]
    fn a_group_returning_after_being_forgotten_is_a_new_alert() {
        let since = 125 * S;
        let (mut ev, metrics, _) = start(stored(State::NoData, since, key("a")));
        let cfg = config(vec![monitor(1)]);
        tick(&mut ev, &cfg, 245 * S);
        tick(&mut ev, &cfg, since + FORGET_AFTER);
        let back = since + FORGET_AFTER + 60 * S;
        *metrics.groups.lock().unwrap() = vec![group("a", 90.0)];
        let ticked = tick(&mut ev, &cfg, back);
        assert_eq!(ticked.changes, [change("a", None, State::Firing, back)]);
    }

    #[test]
    fn an_ungrouped_no_data_alert_is_never_forgotten() {
        let since = 125 * S;
        let (mut ev, _, alerts) = start(stored(State::NoData, since, "{}".into()));
        let cfg = config(vec![ungrouped()]);
        tick(&mut ev, &cfg, 245 * S);
        tick(&mut ev, &cfg, since + FORGET_AFTER + 60 * S);
        tick(&mut ev, &cfg, since + FORGET_AFTER + 120 * S);
        assert!(alerts.forgotten_groups.lock().unwrap().is_empty());
        assert!(alerts.recorded.lock().unwrap().is_empty());
    }

    #[test]
    fn a_failed_forget_keeps_the_group_and_is_retried() {
        let since = 125 * S;
        let (mut ev, _, alerts) = start(stored(State::NoData, since, key("a")));
        let cfg = config(vec![monitor(1)]);
        tick(&mut ev, &cfg, 245 * S);
        alerts.fail.store(true, Ordering::SeqCst);
        let ticked = tick(&mut ev, &cfg, since + FORGET_AFTER);
        assert!(matches!(ticked.failures[..], [(_, Error::Store(_))]));
        alerts.fail.store(false, Ordering::SeqCst);
        tick(&mut ev, &cfg, since + FORGET_AFTER + 10 * S);
        assert_eq!(alerts.forgotten_groups.lock().unwrap().len(), 1);
    }

    #[test]
    fn labels_of_inverts_group_key() {
        let labels = vec![
            ("n".to_string(), None),
            ("e".to_string(), Some(AnyValue::Empty)),
            ("s".to_string(), Some(AnyValue::String("x\"y".into()))),
            ("i".to_string(), Some(AnyValue::Int(-3))),
            ("d".to_string(), Some(AnyValue::Double(1.5))),
            ("nan".to_string(), Some(AnyValue::Double(f64::NAN))),
            ("t".to_string(), Some(AnyValue::Bool(true))),
            ("b".to_string(), Some(AnyValue::Bytes(vec![0, 255, 16]))),
            (
                "a".to_string(),
                Some(AnyValue::Array(vec![AnyValue::Int(1), AnyValue::Empty])),
            ),
            (
                "kv".to_string(),
                Some(AnyValue::KeyValueList(vec![KeyValue {
                    key: "k".into(),
                    value: Some(AnyValue::Bool(false)),
                }])),
            ),
        ];
        let key = group_key(&labels);
        assert_eq!(group_key(&labels_of(&key)), key);
        assert_eq!(labels_of(&key).len(), labels.len());
        assert!(labels_of("not json").is_empty());
        assert!(labels_of(r#"{"k":{"i":"x"}}"#).is_empty());
        assert!(labels_of(r#"{"k":{"zz":1}}"#).is_empty());
        assert!(labels_of("{}").is_empty());
    }

    #[test]
    fn going_no_data_restarts_the_seven_day_clock() {
        let (mut ev, _, alerts) = start(stored(State::Ok, 1, key("a")));
        let cfg = config(vec![monitor(1)]);
        tick(&mut ev, &cfg, 125 * S);
        let at = 245 * S;
        tick(&mut ev, &cfg, at);
        tick(&mut ev, &cfg, at + FORGET_AFTER - 60 * S);
        assert!(alerts.forgotten_groups.lock().unwrap().is_empty());
        tick(&mut ev, &cfg, at + FORGET_AFTER);
        assert_eq!(alerts.forgotten_groups.lock().unwrap().len(), 1);
    }

    #[test]
    fn recovering_and_vanishing_again_restarts_the_clock() {
        let (mut ev, metrics, alerts) = start(stored(State::Ok, 1, key("a")));
        let cfg = config(vec![monitor(1)]);
        tick(&mut ev, &cfg, 125 * S);
        tick(&mut ev, &cfg, 245 * S);
        *metrics.groups.lock().unwrap() = vec![group("a", 10.0)];
        tick(&mut ev, &cfg, 305 * S);
        *metrics.groups.lock().unwrap() = Vec::new();
        let again = 365 * S;
        tick(&mut ev, &cfg, again);
        tick(&mut ev, &cfg, again + FORGET_AFTER - 60 * S);
        assert!(alerts.forgotten_groups.lock().unwrap().is_empty());
        tick(&mut ev, &cfg, again + FORGET_AFTER);
        assert_eq!(alerts.forgotten_groups.lock().unwrap().len(), 1);
    }

    #[test]
    fn for_does_not_delay_no_data_but_applies_to_recovery_firing() {
        let (mut ev, _, _) = start(stored(State::Ok, 1, key("a")));
        tick(&mut ev, &config(vec![monitor(3)]), 125 * S);
        let ticked = tick(&mut ev, &config(vec![monitor(3)]), 245 * S);
        assert_eq!(
            ticked.changes,
            [change("a", Some(State::Ok), State::NoData, 245 * S)]
        );

        let (mut ev, metrics, _) = start(stored(State::NoData, 1, key("a")));
        let cfg = config(vec![monitor(3)]);
        *metrics.groups.lock().unwrap() = vec![group("a", 90.0)];
        let first = tick(&mut ev, &cfg, 125 * S);
        assert_eq!(
            first.changes,
            [change("a", Some(State::NoData), State::Ok, 125 * S)]
        );
        assert!(tick(&mut ev, &cfg, 185 * S).changes.is_empty());
        let third = tick(&mut ev, &cfg, 245 * S);
        assert_eq!(
            third.changes,
            [change("a", Some(State::Ok), State::Firing, 245 * S)]
        );
    }

    #[test]
    fn a_firing_alert_goes_no_data() {
        let (mut ev, _, _) = start(stored(State::Firing, 1, key("a")));
        let cfg = config(vec![monitor(1)]);
        tick(&mut ev, &cfg, 125 * S);
        let ticked = tick(&mut ev, &cfg, 245 * S);
        assert_eq!(
            ticked.changes,
            [change("a", Some(State::Firing), State::NoData, 245 * S)]
        );
    }

    #[test]
    fn a_group_with_a_null_value_counts_as_no_data() {
        let (mut ev, metrics, _) = start(stored(State::Ok, 1, key("a")));
        *metrics.groups.lock().unwrap() = vec![MetricGroup {
            labels: labels("a"),
            values: vec![None],
        }];
        let cfg = config(vec![monitor(1)]);
        tick(&mut ev, &cfg, 125 * S);
        let ticked = tick(&mut ev, &cfg, 245 * S);
        assert_eq!(
            ticked.changes,
            [change("a", Some(State::Ok), State::NoData, 245 * S)]
        );
    }

    #[test]
    fn a_monitor_added_later_is_not_judged_on_a_step_before_it() {
        let (mut ev, _, alerts) = start(Alerts::default());
        tick(&mut ev, &config(vec![monitor(1)]), 125 * S);
        tick(&mut ev, &config(vec![monitor(1)]), 605 * S);
        let mut added = ungrouped();
        added.name = "cold".into();
        let cfg = config(vec![monitor(1), added]);
        tick(&mut ev, &cfg, 665 * S);
        tick(&mut ev, &cfg, 725 * S);
        assert!(
            alerts
                .recorded
                .lock()
                .unwrap()
                .iter()
                .all(|c| c.monitor != "cold")
        );
        let ticked = tick(&mut ev, &cfg, 785 * S);
        assert_eq!(ticked.changes.len(), 1);
        assert_eq!(ticked.changes[0].monitor, "cold");
        assert_eq!(ticked.changes[0].to, State::NoData);
    }

    #[test]
    fn a_monitor_whose_query_changed_is_not_judged_on_a_step_before_it() {
        let (mut ev, _, alerts) = start(Alerts::default());
        let mut m = ungrouped();
        tick(&mut ev, &config(vec![m.clone()]), 125 * S);
        tick(&mut ev, &config(vec![m.clone()]), 245 * S);
        assert_eq!(alerts.recorded.lock().unwrap().len(), 1);
        metric_mut(&mut m).metric = "other".into();
        let cfg = config(vec![m]);
        tick(&mut ev, &cfg, 605 * S);
        tick(&mut ev, &cfg, 665 * S);
        assert_eq!(alerts.recorded.lock().unwrap().len(), 1);
        tick(&mut ev, &cfg, 725 * S);
        assert_eq!(alerts.recorded.lock().unwrap().len(), 2);
    }

    fn log_monitor(for_evaluations: u32, by: &[&str]) -> Monitor {
        Monitor {
            name: "lines".into(),
            query: MonitorQuery::Logs(LogMonitorQuery {
                service: Some("api".into()),
                min_severity: Some(Severity::Error),
                attributes: Vec::new(),
                text: None,
                by: by.iter().map(|b| (*b).to_owned()).collect(),
                step_secs: 60,
            }),
            condition: Condition {
                comparison: Comparison::Gt,
                threshold: 5.0,
            },
            interval_secs: 10,
            for_evaluations,
            no_data: true,
            connectors: Vec::new(),
        }
    }

    fn service_labels(service: &str) -> Vec<(String, Option<AnyValue>)> {
        vec![(
            "service.name".into(),
            Some(AnyValue::String(service.into())),
        )]
    }

    fn lines(service: &str, count: u64) -> LogCount {
        LogCount {
            labels: service_labels(service),
            count,
        }
    }

    fn total(count: u64) -> LogCount {
        LogCount {
            labels: Vec::new(),
            count,
        }
    }

    fn states(alerts: &Alerts) -> Vec<(String, Option<State>, State)> {
        alerts
            .recorded
            .lock()
            .unwrap()
            .iter()
            .map(|c| (c.group.clone(), c.from, c.to))
            .collect()
    }

    #[test]
    fn a_log_monitor_counts_the_last_step_and_honours_for() {
        let (mut ev, metrics, alerts) = start(Alerts::default());
        let m = log_monitor(2, &[]);
        let cfg = config(vec![m.clone()]);
        *metrics.counts.lock().unwrap() = vec![total(9)];
        tick(&mut ev, &cfg, 125 * S);
        assert_eq!(
            *metrics.count_queries.lock().unwrap(),
            [log_query(&m).to_log_count_query(60 * S, 120 * S)]
        );
        assert!(metrics.queries.lock().unwrap().is_empty());
        tick(&mut ev, &cfg, 185 * S);
        *metrics.counts.lock().unwrap() = vec![total(1)];
        tick(&mut ev, &cfg, 245 * S);
        assert_eq!(
            states(&alerts),
            [
                ("{}".to_string(), None, State::Ok),
                ("{}".to_string(), Some(State::Ok), State::Firing),
                ("{}".to_string(), Some(State::Firing), State::Ok),
            ]
        );
    }

    fn log_query(m: &Monitor) -> &LogMonitorQuery {
        let MonitorQuery::Logs(q) = &m.query else {
            panic!("not a logs query");
        };
        q
    }

    #[test]
    fn a_grouped_log_monitor_has_one_alert_per_group() {
        let (mut ev, metrics, alerts) = start(Alerts::default());
        *metrics.counts.lock().unwrap() = vec![lines("a", 9), lines("b", 1)];
        let cfg = config(vec![log_monitor(1, &["service.name"])]);
        let ticked = tick(&mut ev, &cfg, 125 * S);
        assert_eq!(ticked.changes.len(), 2);
        assert_eq!(
            states(&alerts),
            [
                (group_key(&service_labels("a")), None, State::Firing),
                (group_key(&service_labels("b")), None, State::Ok),
            ]
        );
        assert_eq!(ticked.changes[0].labels, "service.name=a");
    }

    #[test]
    fn an_absent_log_group_counts_zero_and_stays_tracked() {
        for (comparison, threshold, expected) in [
            (Comparison::Gt, 0.0, State::Ok),
            (Comparison::Lt, 1.0, State::Firing),
        ] {
            let (mut ev, metrics, alerts) = start(Alerts::default());
            let mut m = log_monitor(1, &["service.name"]);
            m.condition = Condition {
                comparison,
                threshold,
            };
            let cfg = config(vec![m]);
            *metrics.counts.lock().unwrap() = vec![lines("a", 3)];
            tick(&mut ev, &cfg, 125 * S);
            *metrics.counts.lock().unwrap() = Vec::new();
            for step in 2..12 {
                tick(&mut ev, &cfg, (step * 60 + 5) * S);
            }
            let key = group_key(&service_labels("a"));
            assert_eq!(ev.groups["lines"][&key].state, expected);
            assert_eq!(alerts.recorded.lock().unwrap().len(), 2);
            assert!(
                alerts
                    .recorded
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|c| c.to != State::NoData)
            );
        }
    }

    #[test]
    fn a_restored_log_group_without_lines_is_judged_zero() {
        let key = group_key(&service_labels("a"));
        let alerts = Alerts::default();
        alerts.stored.lock().unwrap().push(Alert {
            monitor: "lines".into(),
            group: key.clone(),
            state: State::Firing,
            since_unix_nano: 1,
            notification_failed: false,
        });
        let (mut ev, _, alerts) = start(alerts);
        let mut m = log_monitor(1, &["service.name"]);
        m.condition.threshold = 0.0;
        tick(&mut ev, &config(vec![m]), 125 * S);
        assert_eq!(states(&alerts), [(key, Some(State::Firing), State::Ok)]);
    }

    #[test]
    fn a_log_monitor_never_goes_no_data_or_forgets_groups() {
        for no_data in [true, false] {
            for by in [&[][..], &["service.name"][..]] {
                let (mut ev, metrics, alerts) = start(Alerts::default());
                let mut m = log_monitor(1, by);
                m.no_data = no_data;
                let cfg = config(vec![m]);
                let first = if by.is_empty() {
                    total(9)
                } else {
                    lines("a", 9)
                };
                *metrics.counts.lock().unwrap() = vec![first];
                tick(&mut ev, &cfg, 125 * S);
                *metrics.counts.lock().unwrap() = Vec::new();
                for days in [1, 3, 8, 9] {
                    tick(&mut ev, &cfg, (days * 86_400 + 125) * S);
                }
                assert!(
                    alerts
                        .recorded
                        .lock()
                        .unwrap()
                        .iter()
                        .all(|c| c.to != State::NoData)
                );
                assert!(alerts.forgotten_groups.lock().unwrap().is_empty());
                assert_eq!(ev.groups["lines"].len(), 1);
            }
        }
    }

    #[test]
    fn an_ungrouped_log_monitor_without_lines_compares_zero() {
        for (comparison, threshold, expected) in [
            (Comparison::Lt, 1.0, State::Firing),
            (Comparison::Gt, 5.0, State::Ok),
        ] {
            let (mut ev, _, alerts) = start(Alerts::default());
            let mut m = log_monitor(1, &[]);
            m.condition = Condition {
                comparison,
                threshold,
            };
            tick(&mut ev, &config(vec![m]), 125 * S);
            assert_eq!(states(&alerts), [("{}".to_string(), None, expected)]);
            assert_eq!(alerts.recorded.lock().unwrap()[0].labels, "");
        }
    }

    #[test]
    fn changing_the_signal_or_a_log_filter_forgets_the_alerts() {
        type Edit = fn(&mut LogMonitorQuery);
        let changes: [Edit; 6] = [
            |q| q.service = Some("db".into()),
            |q| q.min_severity = Some(Severity::Warn),
            |q| q.text = Some("boom".into()),
            |q| q.attributes = vec![("k".into(), AnyValue::Int(1))],
            |q| q.by = vec!["host".into()],
            |q| q.step_secs = 120,
        ];
        for change in changes {
            let (mut ev, _, alerts) = start(Alerts::default());
            let mut m = log_monitor(1, &[]);
            tick(&mut ev, &config(vec![m.clone()]), 125 * S);
            change(log_mut(&mut m));
            tick(&mut ev, &config(vec![m]), 245 * S);
            assert_eq!(*alerts.forgotten.lock().unwrap(), ["lines"]);
        }
        let (mut ev, _, alerts) = start(Alerts::default());
        tick(&mut ev, &config(vec![log_monitor(1, &[])]), 125 * S);
        let mut metrics = monitor(1);
        metrics.name = "lines".into();
        tick(&mut ev, &config(vec![metrics]), 245 * S);
        assert_eq!(*alerts.forgotten.lock().unwrap(), ["lines"]);
        assert!(alerts.forgotten_groups.lock().unwrap().is_empty());
    }
}
