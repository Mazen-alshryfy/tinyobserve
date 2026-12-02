//! Alert monitors: config, evaluation of metric conditions into alert states, and notification
//! dispatch through storage and sender traits.

#![warn(missing_docs)]

use std::collections::{BTreeMap, HashSet};

use serde::de::Error as _;
use serde::{Deserialize, Deserializer};
use tinyobserve_telemetry::{Aggregation, AnyValue, MetricQuery};

mod evaluate;
mod evaluator;
mod notify;
mod query;

pub use evaluate::*;
pub use evaluator::*;
pub use notify::*;
pub use query::*;

/// The `alerting` config section: monitors and the connectors they notify.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Alert rules, each evaluated on its own schedule.
    #[serde(deserialize_with = "monitors")]
    pub monitors: Vec<Monitor>,
    /// Notification targets, referenced by name from monitors.
    #[serde(deserialize_with = "connectors")]
    pub connectors: Vec<Connector>,
}

/// An alert rule: a metric or log query, a condition on its value and who to notify.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Monitor {
    /// Unique name; identifies the monitor and its alerts.
    pub name: String,
    /// What is measured on each evaluation.
    pub query: MonitorQuery,
    /// Fires when this holds for the evaluated value.
    pub condition: Condition,
    /// Seconds between evaluations, at least 1.
    pub interval_secs: u64,
    /// Consecutive evaluations the condition must hold before firing, at least 1. Set as `for`.
    #[serde(rename = "for", default = "one")]
    pub for_evaluations: u32,
    /// Whether a group without data moves to `no_data`. A log monitor refuses it at load: a group
    /// without matching lines counts 0.
    #[serde(default = "yes")]
    pub no_data: bool,
    /// Names of the connectors notified on a state change.
    #[serde(default)]
    pub connectors: Vec<String>,
}

fn one() -> u32 {
    1
}

fn yes() -> bool {
    true
}

/// Metric query of a monitor, run over the last complete step.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricMonitorQuery {
    /// Metric name.
    pub metric: String,
    /// Filters as scalar key-value pairs, kept sorted by key.
    #[serde(default, deserialize_with = "attributes")]
    pub attributes: Vec<(String, AnyValue)>,
    /// Attribute keys that split the metric into groups, each with its own alert.
    #[serde(default)]
    pub by: Vec<String>,
    /// How the points of a step are combined.
    pub aggregation: Aggregation,
    /// Step width in seconds, at least 1.
    pub step_secs: u64,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Scalar {
    Bool(bool),
    Int(i64),
    Double(f64),
    String(String),
}

// A sorted map keeps the attribute order stable.
fn attributes<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<(String, AnyValue)>, D::Error> {
    let map = BTreeMap::<String, Scalar>::deserialize(d)?;
    Ok(map
        .into_iter()
        .map(|(key, scalar)| {
            let value = match scalar {
                Scalar::Bool(v) => AnyValue::Bool(v),
                Scalar::Int(v) => AnyValue::Int(v),
                Scalar::Double(v) => AnyValue::Double(v),
                Scalar::String(v) => AnyValue::String(v),
            };
            (key, value)
        })
        .collect())
}

impl MetricMonitorQuery {
    /// Builds the telemetry query for `[start_unix_nano, end_unix_nano)`, with `step_secs` converted to nanoseconds.
    #[must_use]
    pub fn to_metric_query(&self, start_unix_nano: u64, end_unix_nano: u64) -> MetricQuery {
        MetricQuery {
            name: self.metric.clone(),
            start_unix_nano,
            end_unix_nano,
            step_nanos: self.step_secs.saturating_mul(1_000_000_000),
            attributes: self.attributes.clone(),
            by: self.by.clone(),
            aggregation: self.aggregation,
        }
    }
}

/// How an aggregated value is compared to the threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Comparison {
    /// Greater than.
    #[serde(rename = ">")]
    Gt,
    /// Greater than or equal.
    #[serde(rename = ">=")]
    Ge,
    /// Less than.
    #[serde(rename = "<")]
    Lt,
    /// Less than or equal.
    #[serde(rename = "<=")]
    Le,
}

/// Threshold test on an aggregated value.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Condition {
    /// Operator applied as `value <op> threshold`.
    pub comparison: Comparison,
    /// Finite value to compare against.
    pub threshold: f64,
}

impl Condition {
    /// Whether `value` satisfies the comparison; never true for NaN.
    #[must_use]
    pub fn holds(&self, value: f64) -> bool {
        match self.comparison {
            Comparison::Gt => value > self.threshold,
            Comparison::Ge => value >= self.threshold,
            Comparison::Lt => value < self.threshold,
            Comparison::Le => value <= self.threshold,
        }
    }
}

/// A notification target. `type` picks the variant and defaults to `ntfy`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Connector {
    /// An ntfy topic.
    Ntfy(NtfyConnector),
    /// An HTTP endpoint that receives a JSON body.
    Webhook(WebhookConnector),
}

impl Connector {
    /// Unique name that monitors refer to.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Ntfy(c) => &c.name,
            Self::Webhook(c) => &c.name,
        }
    }
}

// The tag is optional in the file, so add it before the enum reads the entry.
fn connectors<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Connector>, D::Error> {
    let entries = Vec::<serde_json::Map<String, serde_json::Value>>::deserialize(d)?;
    entries
        .into_iter()
        .enumerate()
        .map(|(i, mut entry)| {
            entry.entry("type").or_insert_with(|| "ntfy".into());
            Connector::deserialize(serde_json::Value::Object(entry))
                .map_err(|e| D::Error::custom(format!("alerting.connectors[{i}] {e}")))
        })
        .collect()
}

/// An ntfy topic that receives notifications.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NtfyConnector {
    /// Unique name that monitors refer to.
    pub name: String,
    /// Base `http` or `https` URL of the ntfy server, without credentials.
    pub server: String,
    /// Topic to publish to.
    pub topic: String,
    /// Name of the environment variable that holds an access token, if one is needed.
    #[serde(default)]
    pub token_env: Option<String>,
}

impl std::fmt::Debug for NtfyConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            name,
            server,
            topic,
            token_env,
        } = self;
        f.debug_struct("NtfyConnector")
            .field("name", name)
            .field("server", server)
            .field("topic", topic)
            .field("token_env", &token_env.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

/// An HTTP endpoint that receives each state change as a JSON POST.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebhookConnector {
    /// Unique name that monitors refer to.
    pub name: String,
    /// `http` or `https` URL to POST to, without credentials.
    pub url: String,
    /// Name of the environment variable that holds a Bearer token, if one is needed.
    #[serde(default)]
    pub token_env: Option<String>,
}

// The url can hold a secret, so Debug never prints it.
impl std::fmt::Debug for WebhookConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            name,
            url: _,
            token_env,
        } = self;
        f.debug_struct("WebhookConnector")
            .field("name", name)
            .field("url", &"<redacted>")
            .field("token_env", &token_env.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

/// A config setting that failed validation, naming the setting and the problem.
#[derive(Debug, thiserror::Error)]
#[error("alerting.{setting} {problem}")]
pub struct ConfigError {
    setting: String,
    problem: String,
}

fn refuse(setting: String, problem: impl Into<String>) -> ConfigError {
    ConfigError {
        setting,
        problem: problem.into(),
    }
}

fn http_url_ok(url: &str) -> bool {
    url.parse::<http::Uri>().is_ok_and(|u| {
        matches!(u.scheme_str(), Some("http" | "https"))
            && u.host().is_some_and(|h| !h.is_empty())
            && u.authority().is_some_and(|a| {
                !a.as_str().contains('@') &&
                // Uri accepts a non-numeric port, so check it here.
                match a.as_str().rsplit_once(':') {
                    Some((_, port)) if !port.contains(']') => port.parse::<u16>().is_ok(),
                    _ => true,
                }
            })
    })
}

impl Config {
    /// Checks names, URLs, intervals and references between monitors and connectors. `env` looks up the variables named by `token_env`.
    pub fn validate(&self, env: impl Fn(&str) -> Option<String>) -> Result<(), ConfigError> {
        let mut names = HashSet::new();
        for (i, c) in self.connectors.iter().enumerate() {
            let at = |field: &str| format!("connectors[{i}].{field}");
            let name = c.name();
            if name.is_empty() {
                return Err(refuse(at("name"), "must not be empty"));
            }
            if !names.insert(name) {
                return Err(refuse(at("name"), format!("{name:?} is duplicated")));
            }
            let (url_field, url, topic, token_env) = match c {
                Connector::Ntfy(n) => ("server", &n.server, Some(&n.topic), &n.token_env),
                Connector::Webhook(w) => ("url", &w.url, None, &w.token_env),
            };
            if !http_url_ok(url) {
                return Err(refuse(
                    at(url_field),
                    "must be an http:// or https:// URL with a host, a valid port and no credentials",
                ));
            }
            if topic.is_some_and(String::is_empty) {
                return Err(refuse(at("topic"), "must not be empty"));
            }
            if let Some(var) = token_env {
                if var.is_empty() {
                    return Err(refuse(at("token_env"), "must not be empty"));
                }
                if env(var).is_none_or(|v| v.is_empty()) {
                    return Err(refuse(
                        at("token_env"),
                        format!("names {var:?}, which is unset or empty"),
                    ));
                }
            }
        }
        let mut monitors = HashSet::new();
        for (i, m) in self.monitors.iter().enumerate() {
            let at = |field: &str| format!("monitors[{i}].{field}");
            if m.name.is_empty() {
                return Err(refuse(at("name"), "must not be empty"));
            }
            if !monitors.insert(m.name.as_str()) {
                return Err(refuse(at("name"), format!("{:?} is duplicated", m.name)));
            }
            if m.interval_secs == 0 {
                return Err(refuse(at("interval_secs"), "must be at least 1"));
            }
            if m.for_evaluations == 0 {
                return Err(refuse(at("for"), "must be at least 1"));
            }
            if m.query.step_secs() == 0 {
                return Err(refuse(at("query.step_secs"), "must be at least 1"));
            }
            if m.query.step_secs().checked_mul(1_000_000_000).is_none() {
                return Err(refuse(at("query.step_secs"), "is too large"));
            }
            match &m.query {
                MonitorQuery::Metrics(q) if q.metric.is_empty() => {
                    return Err(refuse(at("query.metric"), "must not be empty"));
                }
                MonitorQuery::Logs(q) if q.service.as_deref() == Some("") => {
                    return Err(refuse(at("query.service"), "must not be empty"));
                }
                _ => {}
            }
            let mut labels = HashSet::new();
            for (j, label) in m.query.by().iter().enumerate() {
                if !labels.insert(label.as_str()) {
                    return Err(refuse(
                        at(&format!("query.by[{j}]")),
                        format!("{label:?} is repeated"),
                    ));
                }
            }
            if !m.condition.threshold.is_finite() {
                return Err(refuse(at("condition.threshold"), "must be finite"));
            }
            for (j, name) in m.connectors.iter().enumerate() {
                if !names.contains(name.as_str()) {
                    return Err(refuse(
                        at(&format!("connectors[{j}]")),
                        format!("{name:?} is not a configured connector"),
                    ));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_condition_holds_by_its_comparison_and_never_for_nan() {
        let holds = |comparison, value| {
            Condition {
                comparison,
                threshold: 5.0,
            }
            .holds(value)
        };
        assert!(holds(Comparison::Gt, 6.0) && !holds(Comparison::Gt, 5.0));
        assert!(holds(Comparison::Ge, 5.0) && !holds(Comparison::Ge, 4.0));
        assert!(holds(Comparison::Lt, 4.0) && !holds(Comparison::Lt, 5.0));
        assert!(holds(Comparison::Le, 5.0) && !holds(Comparison::Le, 6.0));
        for c in [
            Comparison::Gt,
            Comparison::Ge,
            Comparison::Lt,
            Comparison::Le,
        ] {
            assert!(!holds(c, f64::NAN));
        }
    }

    const FULL: &str = r#"
[[connectors]]
name = "phone"
server = "https://ntfy.sh"
topic = "alerts"
token_env = "NTFY_TOKEN"

[[monitors]]
name = "cpu"
interval_secs = 60
for = 3
no_data = false
connectors = ["phone"]

[monitors.query]
metric = "system.cpu"
by = ["host"]
aggregation = "avg"
step_secs = 30

[monitors.query.attributes]
state = "user"
ok = true
core = 2
ratio = 0.5

[monitors.condition]
comparison = ">="
threshold = 90
"#;

    const MINIMAL: &str = r#"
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

    fn env_ok(_: &str) -> Option<String> {
        Some("secret".into())
    }

    fn full() -> Config {
        toml::from_str(FULL).unwrap()
    }

    fn metric(m: &Monitor) -> &MetricMonitorQuery {
        let MonitorQuery::Metrics(q) = &m.query else {
            panic!("not a metrics query");
        };
        q
    }

    fn metric_mut(c: &mut Config) -> &mut MetricMonitorQuery {
        let MonitorQuery::Metrics(q) = &mut c.monitors[0].query else {
            panic!("not a metrics query");
        };
        q
    }

    fn ntfy(config: &mut Config) -> &mut NtfyConnector {
        let Connector::Ntfy(c) = &mut config.connectors[0] else {
            panic!("not an ntfy connector");
        };
        c
    }

    fn refusal(text: &str) -> String {
        toml::from_str::<Config>(text)
            .unwrap_err()
            .message()
            .to_string()
    }

    #[test]
    #[allow(clippy::float_cmp)]
    fn parses_full_config() {
        let mut config = full();
        let m = &config.monitors[0];
        assert_eq!(m.for_evaluations, 3);
        assert!(!m.no_data);
        assert_eq!(m.connectors, ["phone"]);
        assert_eq!(m.condition.comparison, Comparison::Ge);
        assert_eq!(m.condition.threshold, 90.0);
        assert_eq!(metric(m).aggregation, Aggregation::Avg);
        assert_eq!(ntfy(&mut config).token_env.as_deref(), Some("NTFY_TOKEN"));
        config.validate(env_ok).unwrap();
    }

    #[test]
    fn applies_defaults() {
        let config: Config = toml::from_str(MINIMAL).unwrap();
        let m = &config.monitors[0];
        assert_eq!(m.for_evaluations, 1);
        assert!(m.no_data);
        assert!(m.connectors.is_empty());
        assert!(metric(m).by.is_empty());
        assert!(metric(m).attributes.is_empty());
        assert_eq!(m.condition.comparison, Comparison::Lt);
        config.validate(env_ok).unwrap();
    }

    #[test]
    fn maps_attribute_scalars() {
        assert_eq!(
            metric(&full().monitors[0]).attributes,
            [
                ("core".to_string(), AnyValue::Int(2)),
                ("ok".to_string(), AnyValue::Bool(true)),
                ("ratio".to_string(), AnyValue::Double(0.5)),
                ("state".to_string(), AnyValue::String("user".into())),
            ]
        );
    }

    #[test]
    fn refuses_array_attribute() {
        let text = FULL.replace("core = 2", "core = [1, 2]");
        assert!(toml::from_str::<Config>(&text).is_err());
    }

    #[test]
    fn refuses_token_key() {
        let text = FULL.replace("token_env = \"NTFY_TOKEN\"", "token = \"abc\"");
        assert!(toml::from_str::<Config>(&text).is_err());
    }

    #[test]
    fn an_explicit_ntfy_type_equals_the_default() {
        let typed = FULL.replace("name = \"phone\"", "type = \"ntfy\"\nname = \"phone\"");
        assert_eq!(toml::from_str::<Config>(&typed).unwrap(), full());
        assert!(matches!(full().connectors[0], Connector::Ntfy(_)));
    }

    #[test]
    fn a_bad_connector_entry_names_its_index() {
        let cases = [
            ("missing topic", FULL.replace("topic = \"alerts\"\n", "")),
            (
                "unknown key",
                FULL.replace("topic = \"alerts\"", "topic = \"alerts\"\nextra = 1"),
            ),
            (
                "unknown type",
                FULL.replace("name = \"phone\"", "type = \"slack\"\nname = \"phone\""),
            ),
            (
                "ntfy fields on a webhook",
                FULL.replace("name = \"phone\"", "type = \"webhook\"\nname = \"phone\""),
            ),
        ];
        for (label, text) in cases {
            let message = refusal(&text);
            assert!(
                message.starts_with("alerting.connectors[0] "),
                "{label}: {message}"
            );
        }
        assert!(
            refusal(&FULL.replace("topic = \"alerts\"", "topic = \"alerts\"\nextra = 1"))
                .contains("extra")
        );
    }

    const WEBHOOK: &str = r#"
[[connectors]]
type = "webhook"
name = "hook"
url = "https://example.test/hook?x=1"
token_env = "HOOK_TOKEN"
"#;

    #[test]
    fn a_webhook_connector_parses_and_validates() {
        let config: Config = toml::from_str(WEBHOOK).unwrap();
        assert_eq!(
            config.connectors,
            [Connector::Webhook(WebhookConnector {
                name: "hook".into(),
                url: "https://example.test/hook?x=1".into(),
                token_env: Some("HOOK_TOKEN".into()),
            })]
        );
        assert_eq!(config.connectors[0].name(), "hook");
        config.validate(env_ok).unwrap();
        assert!(
            config
                .validate(|_| None)
                .unwrap_err()
                .to_string()
                .starts_with("alerting.connectors[0].token_env ")
        );
    }

    #[test]
    fn debug_output_never_holds_the_webhook_url() {
        let text = WEBHOOK.replace("hook?x=1", "hook/s3cret");
        let config: Config = toml::from_str(&text).unwrap();
        let debug = format!("{config:?}");
        assert!(!debug.contains("s3cret"), "{debug}");
        assert!(
            debug.contains("hook") && debug.contains("<redacted>"),
            "{debug}"
        );
    }

    #[test]
    fn a_bad_webhook_entry_is_refused_by_name_and_index() {
        let cases = [
            (
                "missing url",
                WEBHOOK.replace("url = \"https://example.test/hook?x=1\"\n", ""),
            ),
            ("topic", format!("{WEBHOOK}topic = \"t\"\n")),
            ("unknown key", format!("{WEBHOOK}extra = 1\n")),
            ("server", format!("{WEBHOOK}server = \"https://x.test\"\n")),
        ];
        for (label, text) in cases {
            let message = refusal(&text);
            assert!(
                message.starts_with("alerting.connectors[0] "),
                "{label}: {message}"
            );
        }
    }

    #[test]
    fn a_bad_webhook_url_is_refused_without_echoing_it() {
        for url in [
            "hook.example",
            "ftp://hook.example/x",
            "https://user:pw@hook.example",
            "https://hook.example:bad",
        ] {
            let config: Config =
                toml::from_str(&WEBHOOK.replace("https://example.test/hook?x=1", url)).unwrap();
            let message = config.validate(env_ok).unwrap_err().to_string();
            assert!(
                message.starts_with("alerting.connectors[0].url "),
                "{url}: {message}"
            );
            assert!(
                !message.contains(url) && !message.contains("pw"),
                "{message}"
            );
        }
    }

    #[test]
    fn refuses_invalid_settings() {
        type Case = (&'static str, fn(&mut Config), &'static str);
        let cases: [Case; 25] = [
            (
                "monitor name",
                |c| c.monitors[0].name.clear(),
                "monitors[0].name",
            ),
            (
                "duplicate monitor",
                |c| {
                    let m = c.monitors[0].clone();
                    c.monitors.push(m);
                },
                "monitors[1].name",
            ),
            (
                "interval",
                |c| c.monitors[0].interval_secs = 0,
                "monitors[0].interval_secs",
            ),
            (
                "for",
                |c| c.monitors[0].for_evaluations = 0,
                "monitors[0].for",
            ),
            (
                "step",
                |c| metric_mut(c).step_secs = 0,
                "monitors[0].query.step_secs",
            ),
            (
                "metric",
                |c| metric_mut(c).metric.clear(),
                "monitors[0].query.metric",
            ),
            (
                "by",
                |c| metric_mut(c).by = vec!["a".into(), "a".into()],
                "monitors[0].query.by[1]",
            ),
            (
                "threshold",
                |c| c.monitors[0].condition.threshold = f64::NAN,
                "monitors[0].condition.threshold",
            ),
            (
                "unknown connector",
                |c| c.monitors[0].connectors.push("nope".into()),
                "monitors[0].connectors[1]",
            ),
            (
                "connector name",
                |c| ntfy(c).name.clear(),
                "connectors[0].name",
            ),
            (
                "duplicate connector",
                |c| {
                    let k = c.connectors[0].clone();
                    c.connectors.push(k);
                },
                "connectors[1].name",
            ),
            (
                "server",
                |c| ntfy(c).server = "ntfy.sh".into(),
                "connectors[0].server",
            ),
            (
                "server without host",
                |c| ntfy(c).server = "https://".into(),
                "connectors[0].server",
            ),
            (
                "server with path only",
                |c| ntfy(c).server = "http:///x".into(),
                "connectors[0].server",
            ),
            (
                "server with port and no scheme",
                |c| ntfy(c).server = "example.com:8080".into(),
                "connectors[0].server",
            ),
            (
                "server with non-http scheme",
                |c| ntfy(c).server = "ftp://x.com".into(),
                "connectors[0].server",
            ),
            (
                "server with non-numeric port",
                |c| ntfy(c).server = "https://example.com:bad-port".into(),
                "connectors[0].server",
            ),
            (
                "server with port out of range",
                |c| ntfy(c).server = "https://example.com:99999".into(),
                "connectors[0].server",
            ),
            (
                "server with user and password",
                |c| ntfy(c).server = "https://user:secret@example.com:8080".into(),
                "connectors[0].server",
            ),
            (
                "server with user",
                |c| ntfy(c).server = "https://user@example.com".into(),
                "connectors[0].server",
            ),
            (
                "server with userinfo only",
                |c| ntfy(c).server = "https://user@".into(),
                "connectors[0].server",
            ),
            (
                "step overflow",
                |c| metric_mut(c).step_secs = u64::MAX,
                "monitors[0].query.step_secs",
            ),
            ("topic", |c| ntfy(c).topic.clear(), "connectors[0].topic"),
            (
                "empty token_env",
                |c| ntfy(c).token_env = Some(String::new()),
                "connectors[0].token_env",
            ),
            (
                "unset token_env",
                |c| ntfy(c).token_env = Some("MISSING".into()),
                "connectors[0].token_env",
            ),
        ];
        for (label, change, setting) in cases {
            let mut config = full();
            change(&mut config);
            let env = |name: &str| (name == "NTFY_TOKEN").then(|| "secret".to_string());
            let message = config.validate(env).unwrap_err().to_string();
            assert!(
                message.starts_with(&format!("alerting.{setting} ")),
                "{label}: {message}"
            );
        }
    }

    #[test]
    fn accepts_http_and_https_servers() {
        for server in [
            "https://ntfy.sh",
            "http://localhost:8080",
            "https://ntfy.sh/base",
        ] {
            let mut config = full();
            ntfy(&mut config).server = server.into();
            assert!(config.validate(env_ok).is_ok(), "{server}");
        }
    }

    #[test]
    fn token_env_must_be_set_and_not_empty() {
        let config = full();
        config.validate(env_ok).unwrap();
        let unset = config.validate(|_| None).unwrap_err().to_string();
        assert!(unset.contains("\"NTFY_TOKEN\""), "{unset}");
        assert!(config.validate(|_| Some(String::new())).is_err());
    }

    #[test]
    fn unknown_connector_message_quotes_the_name() {
        let mut config = full();
        config.monitors[0].connectors.push("nope".into());
        let message = config.validate(env_ok).unwrap_err().to_string();
        assert!(message.contains("\"nope\""), "{message}");
    }

    #[test]
    fn accepts_monitor_without_connectors() {
        let mut config = full();
        config.monitors[0].connectors.clear();
        config.validate(env_ok).unwrap();
    }

    #[test]
    fn projects_to_metric_query() {
        let full = full();
        let q = metric(&full.monitors[0]);
        let metric = q.to_metric_query(1, 1_000_000_000_000);
        assert_eq!(
            metric,
            MetricQuery {
                name: "system.cpu".into(),
                start_unix_nano: 1,
                end_unix_nano: 1_000_000_000_000,
                step_nanos: 30_000_000_000,
                attributes: q.attributes.clone(),
                by: vec!["host".into()],
                aggregation: Aggregation::Avg,
            }
        );
        assert_eq!(metric.steps().unwrap(), 34);
    }

    fn connector(token_env: Option<&str>) -> Connector {
        Connector::Ntfy(NtfyConnector {
            name: "phone".into(),
            server: "https://ntfy.example".into(),
            topic: "alerts".into(),
            token_env: token_env.map(Into::into),
        })
    }

    fn webhook(token_env: Option<&str>) -> Connector {
        Connector::Webhook(WebhookConnector {
            name: "hook".into(),
            url: "https://hooks.example/s3cret-path".into(),
            token_env: token_env.map(Into::into),
        })
    }

    #[test]
    fn connector_debug_hides_token_env() {
        let connector = connector(Some("NTFY_SECRET_ENV_91"));
        for shown in [format!("{connector:?}"), format!("{connector:#?}")] {
            assert!(!shown.contains("NTFY_SECRET_ENV_91"));
            assert!(shown.contains("[redacted]"));
            assert!(shown.contains("phone"));
            assert!(shown.contains("https://ntfy.example"));
            assert!(shown.contains("alerts"));
        }
    }

    #[test]
    fn webhook_connector_debug_hides_url_and_token_env() {
        let connector = webhook(Some("HOOK_SECRET_ENV_73"));
        for shown in [format!("{connector:?}"), format!("{connector:#?}")] {
            assert!(!shown.contains("HOOK_SECRET_ENV_73"));
            assert!(!shown.contains("s3cret-path"));
            assert!(shown.contains("[redacted]"));
            assert!(shown.contains("hook"));
        }
        let none = format!("{:?}", webhook(None));
        assert!(none.contains("None") && !none.contains("[redacted]"));
    }

    #[test]
    fn connector_debug_keeps_a_missing_token_env_visible() {
        let connector = connector(None);
        for shown in [format!("{connector:?}"), format!("{connector:#?}")] {
            assert!(shown.contains("None"));
            assert!(!shown.contains("[redacted]"));
        }
    }

    #[test]
    fn config_debug_hides_connector_token_env() {
        let config = full();
        for shown in [format!("{config:?}"), format!("{config:#?}")] {
            assert!(!shown.contains("NTFY_TOKEN"));
            assert!(shown.contains("[redacted]"));
        }
    }
}
