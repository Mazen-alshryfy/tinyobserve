use std::future::Future;

use serde::Serialize;
use tinyobserve_telemetry::QueryError;

use crate::Config;

/// Alert state of one group of a monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// The condition does not hold.
    Ok,
    /// The condition held for enough consecutive evaluations.
    Firing,
    /// The group had no value in the last step.
    NoData,
}

impl State {
    /// Stable lowercase name, as stored and serialized.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Firing => "firing",
            Self::NoData => "no_data",
        }
    }

    /// Inverse of `as_str`; `None` for an unknown name.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "ok" => Some(Self::Ok),
            "firing" => Some(Self::Firing),
            "no_data" => Some(Self::NoData),
            _ => None,
        }
    }
}

/// The current state of one group of a monitor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Alert {
    /// Name of the monitor; not serialized.
    #[serde(skip_serializing)]
    pub monitor: String,
    /// Canonical JSON of the `by` label values, `{}` when the monitor is ungrouped.
    pub group: String,
    /// Current state.
    pub state: State,
    /// When the state last changed, in Unix nanoseconds; serialized as a decimal string.
    #[serde(serialize_with = "decimal")]
    pub since_unix_nano: u64,
    /// Whether the notification for the current state change was given up on.
    pub notification_failed: bool,
}

// Epoch nanoseconds exceed JS safe integers, so the API sends them as decimal strings.
#[allow(clippy::trivially_copy_pass_by_ref)] // serde serialize_with passes a reference
fn decimal<S: serde::Serializer>(nanos: &u64, out: S) -> Result<S::Ok, S::Error> {
    out.collect_str(nanos)
}

/// The alerts of one monitor.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct MonitorAlerts {
    /// Monitor name.
    pub name: String,
    /// Alerts sorted by group.
    pub alerts: Vec<Alert>,
}

/// All configured monitors with their alerts.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Overview {
    /// In config order.
    pub monitors: Vec<MonitorAlerts>,
}

/// Monitors in config order, their Alerts sorted by group; Alerts of removed Monitors are dropped.
#[must_use]
pub fn overview(config: &Config, alerts: Vec<Alert>) -> Overview {
    let monitors = config
        .monitors
        .iter()
        .map(|m| {
            let mut alerts: Vec<Alert> = alerts
                .iter()
                .filter(|a| a.monitor == m.name)
                .cloned()
                .collect();
            alerts.sort_by(|a, b| a.group.cmp(&b.group));
            MonitorAlerts {
                name: m.name.clone(),
                alerts,
            }
        })
        .collect();
    Overview { monitors }
}

/// A state change of one alert group, to be stored and notified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// Name of the monitor.
    pub monitor: String,
    /// Group key, as `Alert::group`.
    pub group: String,
    /// Previous state, `None` the first time the group is seen.
    pub from: Option<State>,
    /// New state.
    pub to: State,
    /// Evaluation time in Unix nanoseconds.
    pub at_unix_nano: u64,
    /// Names of the connectors to notify, without duplicates.
    pub connectors: Vec<String>,
    /// Human-readable `by` labels, empty when the monitor is ungrouped.
    pub labels: String,
}

/// Why an evaluation or a notification step failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The metric query was refused or failed.
    #[error("query failed: {0}")]
    Query(#[from] QueryError),
    /// The alert store failed.
    #[error("alert store failed: {0}")]
    Store(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// A notification could not be sent.
    #[error("notification failed: {0}")]
    Send(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// Persistence of alerts and their state changes.
pub trait AlertStore: Send + Sync {
    /// All stored alerts.
    fn alerts(&self) -> impl Future<Output = Result<Vec<Alert>, Error>> + Send;

    /// Each change applies only if the stored state still equals `from`.
    fn record(&self, changes: Vec<Change>) -> impl Future<Output = Result<(), Error>> + Send;

    /// Drops the Alerts of a Monitor and keeps its changes.
    fn forget(&self, monitor: String) -> impl Future<Output = Result<(), Error>> + Send;

    /// Drops the named Alerts only while they are still `no_data`, keeps their changes.
    fn forget_alerts(
        &self,
        monitor: String,
        groups: Vec<String>,
    ) -> impl Future<Output = Result<(), Error>> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_round_trips_through_its_text() {
        for state in [State::Ok, State::Firing, State::NoData] {
            assert_eq!(State::parse(state.as_str()), Some(state));
        }
        assert_eq!(State::parse("resolved"), None);
    }

    fn config(names: &[&str]) -> Config {
        let monitors: String = names
            .iter()
            .map(|name| {
                format!(
                    r#"
[[monitors]]
name = "{name}"
interval_secs = 60

[monitors.query]
metric = "system.cpu"
aggregation = "max"
step_secs = 10

[monitors.condition]
comparison = "<"
threshold = 1.5
"#
                )
            })
            .collect();
        toml::from_str(&monitors).unwrap()
    }

    fn alert(monitor: &str, group: &str, state: State, failed: bool) -> Alert {
        Alert {
            monitor: monitor.into(),
            group: group.into(),
            state,
            since_unix_nano: 7,
            notification_failed: failed,
        }
    }

    #[test]
    fn overview_lists_config_monitors_with_sorted_alerts() {
        let alerts = vec![
            alert("disk", "b", State::Ok, false),
            alert("gone", "a", State::Firing, false),
            alert("cpu", "z", State::Ok, false),
            alert("disk", "a", State::Firing, false),
            alert("cpu", "m", State::Firing, false),
        ];
        let got = overview(&config(&["disk", "idle", "cpu"]), alerts);
        let shape: Vec<(&str, Vec<&str>)> = got
            .monitors
            .iter()
            .map(|m| {
                (
                    m.name.as_str(),
                    m.alerts.iter().map(|a| a.group.as_str()).collect(),
                )
            })
            .collect();
        assert_eq!(
            shape,
            [
                ("disk", vec!["a", "b"]),
                ("idle", vec![]),
                ("cpu", vec!["m", "z"]),
            ]
        );
    }

    #[test]
    fn overview_serializes_no_data_state() {
        let got = overview(
            &config(&["cpu"]),
            vec![alert("cpu", "host=a", State::NoData, false)],
        );
        let value = serde_json::to_value(got).unwrap();
        assert_eq!(value["monitors"][0]["alerts"][0]["state"], "no_data");
    }

    #[test]
    fn overview_serializes_state_time_and_notification_failure() {
        let got = overview(
            &config(&["cpu"]),
            vec![alert("cpu", "host=a", State::Firing, true)],
        );
        assert_eq!(
            serde_json::to_value(got).unwrap(),
            serde_json::json!({"monitors": [{"name": "cpu", "alerts": [{
                "group": "host=a",
                "state": "firing",
                "since_unix_nano": "7",
                "notification_failed": true,
            }]}]})
        );
    }
}
