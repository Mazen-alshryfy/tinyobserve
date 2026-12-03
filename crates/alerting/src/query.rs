use serde::de::Error as _;
use serde::{Deserialize, Deserializer};
use tinyobserve_telemetry::{AnyValue, LogCountQuery, Query, Severity};

use crate::{MetricMonitorQuery, Monitor, attributes};

/// What a monitor measures on each Step. `signal` picks the variant and defaults to `metrics`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "signal", rename_all = "snake_case")]
pub enum MonitorQuery {
    /// An aggregated metric.
    Metrics(MetricMonitorQuery),
    /// A count of matching log lines.
    Logs(LogMonitorQuery),
}

impl MonitorQuery {
    /// Step width in seconds.
    #[must_use]
    pub fn step_secs(&self) -> u64 {
        match self {
            Self::Metrics(q) => q.step_secs,
            Self::Logs(q) => q.step_secs,
        }
    }

    /// Attribute keys that split the result into groups.
    #[must_use]
    pub fn by(&self) -> &[String] {
        match self {
            Self::Metrics(q) => &q.by,
            Self::Logs(q) => &q.by,
        }
    }
}

/// Log query of a monitor: the matching lines of the last complete step are counted.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogMonitorQuery {
    /// Required `service.name` resource attribute.
    pub service: Option<String>,
    /// Lowest severity counted; lines without a severity never match.
    pub min_severity: Option<Severity>,
    /// Filters as scalar key-value pairs, kept sorted by key.
    #[serde(default, deserialize_with = "attributes")]
    pub attributes: Vec<(String, AnyValue)>,
    /// Case-insensitive substring the string body must contain.
    pub text: Option<String>,
    /// Attribute keys that split the count into groups, each with its own alert.
    #[serde(default)]
    pub by: Vec<String>,
    /// Step width in seconds, at least 1.
    pub step_secs: u64,
}

impl LogMonitorQuery {
    /// Builds the telemetry query for `[start_unix_nano, end_unix_nano)`.
    #[must_use]
    pub fn to_log_count_query(&self, start_unix_nano: u64, end_unix_nano: u64) -> LogCountQuery {
        LogCountQuery {
            query: Query {
                start_unix_nano,
                end_unix_nano,
                service: self.service.clone(),
                min_severity_number: self.min_severity.map(Severity::number),
                attributes: self.attributes.clone(),
                text: self.text.clone(),
            },
            by: self.by.clone(),
        }
    }
}

// The signal is optional in the file, so add it before the enum reads the query.
pub(crate) fn monitors<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Monitor>, D::Error> {
    let entries = Vec::<serde_json::Map<String, serde_json::Value>>::deserialize(d)?;
    entries
        .into_iter()
        .enumerate()
        .map(|(i, mut entry)| {
            let has_no_data = entry.contains_key("no_data");
            if let Some(serde_json::Value::Object(query)) = entry.get_mut("query") {
                if has_no_data && query.get("signal").is_some_and(|s| s == "logs") {
                    return Err(D::Error::custom(format!("alerting.monitors[{i}].no_data does not apply to log Monitors, which count 0 when no line matches: remove it")));
                }
                query.entry("signal").or_insert_with(|| "metrics".into());
            }
            Monitor::deserialize(serde_json::Value::Object(entry))
                .map_err(|e| D::Error::custom(format!("alerting.monitors[{i}] {e}")))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use tinyobserve_telemetry::{Aggregation, Quantile};

    use crate::Config;

    use super::*;

    const LOGS: &str = r#"
[[monitors]]
name = "errors"
interval_secs = 30

[monitors.query]
signal = "logs"
service = "api"
min_severity = "error"
text = "timeout"
by = ["host"]
step_secs = 60

[monitors.query.attributes]
route = "/pay"
status = 500

[monitors.condition]
comparison = ">"
threshold = 5
"#;

    const LEGACY: &str = r#"
[[monitors]]
name = "cpu"
interval_secs = 60

[monitors.query]
metric = "system.cpu"
aggregation = "max"
step_secs = 10

[monitors.condition]
comparison = "<"
threshold = 1.5
"#;

    fn refusal(text: &str) -> String {
        toml::from_str::<Config>(text)
            .unwrap_err()
            .message()
            .to_string()
    }

    fn logs() -> Config {
        toml::from_str(LOGS).unwrap()
    }

    #[test]
    fn a_logs_query_parses_and_projects() {
        let config = logs();
        let MonitorQuery::Logs(q) = &config.monitors[0].query else {
            panic!("not a logs query");
        };
        assert_eq!(q.service.as_deref(), Some("api"));
        assert_eq!(q.min_severity, Some(Severity::Error));
        assert_eq!(q.text.as_deref(), Some("timeout"));
        assert_eq!(
            q.attributes,
            [
                ("route".to_string(), AnyValue::String("/pay".into())),
                ("status".to_string(), AnyValue::Int(500)),
            ]
        );
        assert_eq!(
            q.to_log_count_query(1, 61),
            LogCountQuery {
                query: Query {
                    start_unix_nano: 1,
                    end_unix_nano: 61,
                    service: Some("api".into()),
                    min_severity_number: Some(17),
                    attributes: q.attributes.clone(),
                    text: Some("timeout".into()),
                },
                by: vec!["host".into()],
            }
        );
        assert_eq!(config.monitors[0].query.step_secs(), 60);
        assert_eq!(config.monitors[0].query.by(), ["host"]);
        config.validate(|_| None).unwrap();
    }

    #[test]
    fn an_omitted_signal_means_metrics() {
        let config: Config = toml::from_str(LEGACY).unwrap();
        let MonitorQuery::Metrics(q) = &config.monitors[0].query else {
            panic!("not a metrics query");
        };
        assert_eq!(q.aggregation, Aggregation::Max);
        let explicit = LEGACY.replace(
            "[monitors.query]\n",
            "[monitors.query]\nsignal = \"metrics\"\n",
        );
        assert_eq!(toml::from_str::<Config>(&explicit).unwrap(), config);
    }

    fn aggregation_of(value: &str) -> Aggregation {
        let text = LEGACY.replace("\"max\"", value);
        let config: Config = toml::from_str(&text).unwrap();
        let MonitorQuery::Metrics(q) = &config.monitors[0].query else {
            panic!("not a metrics query");
        };
        q.aggregation
    }

    #[test]
    fn a_metric_monitor_takes_any_quantile() {
        let want = Aggregation::Quantile(Quantile::try_from(0.75).unwrap());
        assert_eq!(aggregation_of("{ quantile = 0.75 }"), want);
    }

    #[test]
    fn the_quantile_shortcuts_still_parse() {
        for (name, want) in [
            ("p50", Aggregation::P50),
            ("p95", Aggregation::P95),
            ("p99", Aggregation::P99),
        ] {
            assert_eq!(aggregation_of(&format!("\"{name}\"")), want);
        }
    }

    #[test]
    fn a_log_query_has_only_optional_filters() {
        let text = LOGS
            .replace("service = \"api\"\n", "")
            .replace("min_severity = \"error\"\n", "")
            .replace("text = \"timeout\"\n", "")
            .replace("by = [\"host\"]\n", "");
        let config: Config = toml::from_str(&text).unwrap();
        let MonitorQuery::Logs(q) = &config.monitors[0].query else {
            panic!("not a logs query");
        };
        assert!(q.service.is_none() && q.min_severity.is_none() && q.text.is_none());
        assert!(q.by.is_empty());
    }

    #[test]
    fn a_bad_query_names_its_monitor() {
        let cases = [
            (
                "unknown signal",
                LOGS.replace("signal = \"logs\"", "signal = \"traces\""),
            ),
            (
                "aggregation on logs",
                LOGS.replace("step_secs = 60", "step_secs = 60\naggregation = \"sum\""),
            ),
            (
                "metric on logs",
                LOGS.replace("step_secs = 60", "step_secs = 60\nmetric = \"x\""),
            ),
            ("bad severity", LOGS.replace("\"error\"", "\"loud\"")),
            (
                "array attribute",
                LOGS.replace("status = 500", "status = [1, 2]"),
            ),
            (
                "severity on metrics",
                LEGACY.replace("step_secs = 10", "step_secs = 10\nmin_severity = \"info\""),
            ),
            (
                "text on metrics",
                LEGACY.replace("step_secs = 10", "step_secs = 10\ntext = \"x\""),
            ),
            (
                "service on metrics",
                LEGACY.replace("step_secs = 10", "step_secs = 10\nservice = \"x\""),
            ),
        ];
        for (label, text) in cases {
            let message = refusal(&text);
            assert!(
                message.starts_with("alerting.monitors[0] "),
                "{label}: {message}"
            );
        }
        assert!(refusal(&LOGS.replace("\"error\"", "\"loud\"")).contains("loud"));
    }

    #[test]
    fn no_data_is_refused_on_a_log_monitor() {
        for value in ["true", "false"] {
            let text = LOGS.replace(
                "interval_secs = 30",
                &format!("interval_secs = 30\nno_data = {value}"),
            );
            assert_eq!(
                refusal(&text),
                "alerting.monitors[0].no_data does not apply to log Monitors, which count 0 when no line matches: remove it"
            );
        }
        let metric = LEGACY.replace("interval_secs = 60", "interval_secs = 60\nno_data = false");
        assert!(!toml::from_str::<Config>(&metric).unwrap().monitors[0].no_data);
    }

    #[test]
    fn a_bad_log_query_is_refused_by_validation() {
        type Case = (&'static str, fn(&mut LogMonitorQuery), &'static str);
        let cases: [Case; 4] = [
            (
                "service",
                |q| q.service = Some(String::new()),
                "monitors[0].query.service",
            ),
            ("step", |q| q.step_secs = 0, "monitors[0].query.step_secs"),
            (
                "step overflow",
                |q| q.step_secs = u64::MAX,
                "monitors[0].query.step_secs",
            ),
            (
                "by",
                |q| q.by = vec!["a".into(), "a".into()],
                "monitors[0].query.by[1]",
            ),
        ];
        for (label, change, setting) in cases {
            let mut config = logs();
            let MonitorQuery::Logs(q) = &mut config.monitors[0].query else {
                panic!("not a logs query");
            };
            change(q);
            let message = config.validate(|_| None).unwrap_err().to_string();
            assert!(
                message.starts_with(&format!("alerting.{setting} ")),
                "{label}: {message}"
            );
        }
    }
}
