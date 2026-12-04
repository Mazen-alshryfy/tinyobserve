use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;

use serde::de::{Error as _, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::{Aggregation, Scalar, Severity};

/// A named page of Panels defined in the config file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dashboard {
    /// Unique name; the stable key of the Dashboard in URLs.
    pub name: String,
    /// Heading shown to the reader.
    pub title: String,
    /// Time range the Dashboard opens on.
    pub range: TimeRange,
    /// Attribute the reader can pick a value of for the whole Dashboard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variable: Option<Variable>,
    /// Panels in display order.
    #[serde(default, deserialize_with = "panels")]
    pub panels: Vec<Panel>,
}

/// A Dashboard file: the Dashboard fields without a name, which the file name gives.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DashboardFile {
    /// Heading shown to the reader.
    pub title: String,
    /// Time range the Dashboard opens on.
    pub range: TimeRange,
    /// Attribute the reader can pick a value of for the whole Dashboard.
    #[serde(default)]
    pub variable: Option<Variable>,
    /// Panels in display order.
    #[serde(default, deserialize_with = "panels")]
    pub panels: Vec<Panel>,
}

impl DashboardFile {
    /// The Dashboard this file defines under `name`.
    #[must_use]
    pub fn named(self, name: String) -> Dashboard {
        Dashboard {
            name,
            title: self.title,
            range: self.range,
            variable: self.variable,
            panels: self.panels,
        }
    }
}

/// A time range preset of the time range picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimeRange {
    /// Last 15 minutes.
    #[serde(rename = "15m")]
    Minutes15,
    /// Last hour.
    #[serde(rename = "1h")]
    Hour1,
    /// Last 6 hours.
    #[serde(rename = "6h")]
    Hours6,
    /// Last 24 hours.
    #[serde(rename = "24h")]
    Hours24,
    /// Last 7 days.
    #[serde(rename = "7d")]
    Days7,
    /// Last 31 days.
    #[serde(rename = "31d")]
    Days31,
}

/// An attribute whose value the reader picks for every Panel of a Dashboard.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Variable {
    /// Attribute key the picked value filters on.
    pub attribute: String,
    /// Values the reader can pick from.
    pub values: Vec<Scalar>,
}

/// One chart or tile of a Dashboard, tagged by `kind` in the config.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Panel {
    /// A metric drawn as lines over time.
    Timeseries(TimeseriesPanel),
    /// The newest log lines that match a filter.
    Logs(LogsPanel),
    /// One number per Group over the whole time range.
    Value(TimeseriesPanel),
}

/// The title and metric Query of a metric Panel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeseriesPanel {
    /// Heading of the Panel; the metric and aggregation are shown when unset.
    pub title: Option<String>,
    /// What the Panel draws.
    pub query: PanelQuery,
    /// Limits that colour a value Panel; refused on a timeseries Panel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thresholds: Option<Thresholds>,
}

/// Where a value tile turns Warning or Critical.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Thresholds {
    /// Limit of the Warning level, in the unit of the raw query result.
    pub warn: Option<f64>,
    /// Limit of the Critical level, in the unit of the raw query result.
    pub critical: Option<f64>,
    /// Which direction is bad.
    #[serde(default)]
    pub worse: Worse,
}

/// The direction in which a number gets worse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Worse {
    /// A higher number is worse.
    #[default]
    Higher,
    /// A lower number is worse.
    Lower,
}

/// The metric a Panel draws. The browser picks the step from the time range.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PanelQuery {
    /// Metric name.
    pub metric: String,
    /// How the points of a step are combined.
    pub aggregation: Aggregation,
    /// Attribute keys that split the metric into one line each.
    #[serde(default)]
    pub by: Vec<String>,
    /// Filters as scalar key-value pairs.
    #[serde(default)]
    pub attributes: BTreeMap<String, Scalar>,
}

/// The newest log lines that match a filter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogsPanel {
    /// Heading of the Panel.
    pub title: Option<String>,
    /// Which log lines the Panel lists.
    pub query: LogPanelQuery,
}

/// The filter of a logs Panel; every setting is optional.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogPanelQuery {
    /// Service name.
    pub service: Option<String>,
    /// Lowest severity shown.
    pub min_severity: Option<Severity>,
    /// Case-insensitive substring the body must contain.
    pub text: Option<String>,
    /// Filters as scalar key-value pairs.
    #[serde(default)]
    pub attributes: BTreeMap<String, Scalar>,
}

/// A Dashboard setting that the config refuses; names the setting and the problem, never a value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("dashboards[{index}].{field} {problem}")]
pub struct DashboardError {
    index: usize,
    field: String,
    problem: &'static str,
}

impl DashboardError {
    /// The refused setting, such as `panels[0].query.metric`.
    #[must_use]
    pub fn field(&self) -> &str {
        &self.field
    }

    /// What is wrong with the setting.
    #[must_use]
    pub fn problem(&self) -> &'static str {
        self.problem
    }
}

/// Checks the Dashboards of a config: names are unique and not empty, the Variable has an attribute and distinct values, Panel titles, metrics and logs services are not empty, thresholds only sit on value panels and are ordered, and no Panel filters on the Variable attribute.
///
/// # Errors
/// Returns the first setting that is refused.
pub fn validate_dashboards(dashboards: &[Dashboard]) -> Result<(), DashboardError> {
    for (index, dashboard) in dashboards.iter().enumerate() {
        let refuse = |field: String, problem| DashboardError {
            index,
            field,
            problem,
        };
        if dashboard.name.is_empty() {
            return Err(refuse("name".into(), "must not be empty"));
        }
        if dashboards[..index].iter().any(|d| d.name == dashboard.name) {
            return Err(refuse(
                "name".into(),
                "is already used by another Dashboard",
            ));
        }
        if dashboard.title.is_empty() {
            return Err(refuse("title".into(), "must not be empty"));
        }
        if let Some(variable) = &dashboard.variable {
            if variable.attribute.is_empty() {
                return Err(refuse("variable.attribute".into(), "must not be empty"));
            }
            let values = &variable.values;
            if values.is_empty() {
                return Err(refuse("variable.values".into(), "must not be empty"));
            }
            if let Some(k) = values
                .iter()
                .position(|v| matches!(v, Scalar::Double(d) if !d.is_finite()))
            {
                return Err(refuse(
                    format!("variable.values[{k}]"),
                    "must be a finite number",
                ));
            }
            // The URL carries the value as text, so values that print alike are repeats.
            let text: Vec<String> = values
                .iter()
                .map(|v| match v {
                    Scalar::Bool(v) => v.to_string(),
                    Scalar::Int(v) => v.to_string(),
                    Scalar::Double(v) => v.to_string(),
                    Scalar::String(v) => v.clone(),
                })
                .collect();
            if let Some(k) = (0..text.len()).find(|&k| text[..k].contains(&text[k])) {
                return Err(refuse(
                    format!("variable.values[{k}]"),
                    "repeats an earlier entry",
                ));
            }
        }
        for (j, panel) in dashboard.panels.iter().enumerate() {
            let is_value = matches!(panel, Panel::Value(_));
            match panel {
                Panel::Timeseries(panel) | Panel::Value(panel) => {
                    if panel.title.as_deref() == Some("") {
                        return Err(refuse(format!("panels[{j}].title"), "must not be empty"));
                    }
                    if panel.query.metric.is_empty() {
                        return Err(refuse(
                            format!("panels[{j}].query.metric"),
                            "must not be empty",
                        ));
                    }
                    let by = &panel.query.by;
                    if let Some(k) = (0..by.len()).find(|&k| by[..k].contains(&by[k])) {
                        return Err(refuse(
                            format!("panels[{j}].query.by[{k}]"),
                            "repeats an earlier entry",
                        ));
                    }
                    if let Some(thresholds) = &panel.thresholds {
                        if !is_value {
                            return Err(refuse(
                                format!("panels[{j}].thresholds"),
                                "are only allowed on value panels",
                            ));
                        }
                        if thresholds.warn.is_none() && thresholds.critical.is_none() {
                            return Err(refuse(
                                format!("panels[{j}].thresholds"),
                                "need warn or critical",
                            ));
                        }
                        for (name, limit) in
                            [("warn", thresholds.warn), ("critical", thresholds.critical)]
                        {
                            if limit.is_some_and(|v| !v.is_finite()) {
                                return Err(refuse(
                                    format!("panels[{j}].thresholds.{name}"),
                                    "must be a finite number",
                                ));
                            }
                        }
                        if let (Some(warn), Some(critical)) = (thresholds.warn, thresholds.critical)
                        {
                            let field = format!("panels[{j}].thresholds.warn");
                            match thresholds.worse {
                                Worse::Higher if warn >= critical => {
                                    return Err(refuse(
                                        field,
                                        "must be below critical when higher is worse",
                                    ));
                                }
                                Worse::Lower if warn <= critical => {
                                    return Err(refuse(
                                        field,
                                        "must be above critical when lower is worse",
                                    ));
                                }
                                _ => {}
                            }
                        }
                    }
                }
                Panel::Logs(panel) => {
                    if panel.title.as_deref() == Some("") {
                        return Err(refuse(format!("panels[{j}].title"), "must not be empty"));
                    }
                    if panel.query.service.as_deref() == Some("") {
                        return Err(refuse(
                            format!("panels[{j}].query.service"),
                            "must not be empty",
                        ));
                    }
                }
            }
            let attributes = match panel {
                Panel::Timeseries(panel) | Panel::Value(panel) => &panel.query.attributes,
                Panel::Logs(panel) => &panel.query.attributes,
            };
            if let Some(variable) = &dashboard.variable
                && attributes.contains_key(&variable.attribute)
            {
                return Err(refuse(
                    format!("panels[{j}].query.attributes"),
                    "must not set the Variable attribute",
                ));
            }
        }
    }
    Ok(())
}

/// Reads the `dashboards` list, prefixing an element error with `dashboards[i]`.
///
/// # Errors
/// Fails when the list or one of its elements does not parse.
pub fn dashboards<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Dashboard>, D::Error> {
    indexed(d, "dashboards")
}

fn panels<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Panel>, D::Error> {
    indexed(d, "panels")
}

fn indexed<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    d: D,
    name: &'static str,
) -> Result<Vec<T>, D::Error> {
    struct Indexed<T>(&'static str, PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for Indexed<T> {
        type Value = Vec<T>;

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            write!(f, "a list of {}", self.0)
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<T>, A::Error> {
            let mut items = Vec::new();
            loop {
                let i = items.len();
                match seq.next_element::<T>() {
                    Ok(Some(item)) => items.push(item),
                    Ok(None) => return Ok(items),
                    Err(e) => {
                        let message = e.to_string();
                        // A nested path already names its list: join it with a dot.
                        let sep = if message.starts_with("panels[") {
                            '.'
                        } else {
                            ' '
                        };
                        return Err(A::Error::custom(format!("{}[{i}]{sep}{message}", self.0)));
                    }
                }
            }
        }
    }

    d.deserialize_seq(Indexed(name, PhantomData))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct File {
        #[serde(default, deserialize_with = "dashboards")]
        dashboards: Vec<Dashboard>,
    }

    fn parse(text: &str) -> Result<Vec<Dashboard>, String> {
        toml::from_str::<File>(text)
            .map(|f| f.dashboards)
            .map_err(|e| e.message().to_string())
    }

    const HEAD: &str = "[[dashboards]]\nname = \"a\"\ntitle = \"A\"\nrange = \"6h\"\n";
    const PANEL: &str = "[[dashboards.panels]]\nkind = \"timeseries\"\n[dashboards.panels.query]\nmetric = \"m\"\naggregation = \"rate\"\n";

    fn rejected(extra: &str, path: &str) {
        let err = parse(&format!("{HEAD}{extra}")).unwrap_err();
        assert!(err.starts_with(path), "{err}");
    }

    const FILE: &str = "title = \"A\"\nrange = \"6h\"\n[variable]\nattribute = \"env\"\nvalues = [\"a\"]\n[[panels]]\nkind = \"timeseries\"\n[panels.query]\nmetric = \"m\"\naggregation = \"rate\"\n";

    fn file_error(text: &str) -> String {
        toml::from_str::<DashboardFile>(text)
            .unwrap_err()
            .message()
            .to_string()
    }

    #[test]
    fn a_top_level_file_parses() {
        let file: DashboardFile = toml::from_str(FILE).unwrap();
        let dashboard = file.named("x".into());
        assert_eq!(dashboard.name, "x");
        assert_eq!(dashboard.title, "A");
        assert_eq!(dashboard.range, TimeRange::Hours6);
        assert!(dashboard.variable.is_some());
        assert_eq!(dashboard.panels.len(), 1);
    }

    #[test]
    fn a_file_refuses_a_name_and_a_wrapper() {
        assert!(file_error(&format!("name = \"a\"\n{FILE}")).contains("unknown field"));
        assert!(file_error(&format!("[[dashboards]]\n{FILE}")).contains("unknown field"));
    }

    #[test]
    fn a_file_panel_error_is_indexed() {
        let err = file_error(&format!("{FILE}bogus = 1\n"));
        assert!(err.starts_with("panels[0]"), "{err}");
    }

    #[test]
    fn the_error_getters_name_the_setting() {
        let mut file: DashboardFile = toml::from_str(FILE).unwrap();
        let Panel::Timeseries(panel) = &mut file.panels[0] else {
            panic!("expected a timeseries Panel");
        };
        panel.query.metric.clear();
        let err = validate_dashboards(&[file.named("x".into())]).unwrap_err();
        assert_eq!(err.field(), "panels[0].query.metric");
        assert_eq!(err.problem(), "must not be empty");
    }

    #[test]
    fn a_panel_takes_any_quantile() {
        let text = format!(
            "{HEAD}[[dashboards.panels]]\nkind = \"timeseries\"\n\
             [dashboards.panels.query]\nmetric = \"m\"\naggregation = {{ quantile = 0.75 }}\n"
        );
        let found = parse(&text).unwrap();
        let Panel::Timeseries(panel) = &found[0].panels[0] else {
            panic!("expected a timeseries Panel");
        };
        let json = serde_json::to_string(&panel.query).unwrap();
        assert!(
            json.contains("\"aggregation\":{\"quantile\":0.75}"),
            "{json}"
        );
    }

    #[test]
    fn a_full_example_parses() {
        let text = format!(
            "{HEAD}[[dashboards.panels]]\nkind = \"timeseries\"\ntitle = \"Rate\"\n\
             [dashboards.panels.query]\nmetric = \"http.requests\"\naggregation = \"p95\"\n\
             by = [\"route\"]\n[dashboards.panels.query.attributes]\nok = true\nn = 3\nf = 1.5\ns = \"x\"\n\
             [[dashboards]]\nname = \"b\"\ntitle = \"B\"\nrange = \"31d\"\n"
        );
        let found = parse(&text).unwrap();
        assert_eq!(found.len(), 2);
        assert!(found[1].panels.is_empty());
        let Panel::Timeseries(panel) = &found[0].panels[0] else {
            panic!("expected a timeseries Panel");
        };
        assert_eq!(panel.title.as_deref(), Some("Rate"));
        assert_eq!(panel.query.aggregation, Aggregation::P95);
        assert_eq!(panel.query.by, ["route"]);
        assert_eq!(
            panel.query.attributes,
            BTreeMap::from([
                ("f".to_string(), Scalar::Double(1.5)),
                ("n".to_string(), Scalar::Int(3)),
                ("ok".to_string(), Scalar::Bool(true)),
                ("s".to_string(), Scalar::String("x".into())),
            ])
        );
        assert_eq!(validate_dashboards(&found), Ok(()));
    }

    #[test]
    fn serde_errors_carry_the_path() {
        rejected("bogus = 1\n", "dashboards[0] unknown field");
        rejected(
            &format!("{PANEL}bogus = 1\n"),
            "dashboards[0].panels[0] unknown field",
        );
        rejected(
            &PANEL.replace(
                "[dashboards.panels.query]",
                "[dashboards.panels.query]\nx = 1",
            ),
            "dashboards[0].panels[0] unknown field",
        );
        rejected(
            &PANEL.replace("rate", "median"),
            "dashboards[0].panels[0] unknown variant",
        );
        rejected(
            &PANEL.replace("timeseries", "gauge"),
            "dashboards[0].panels[0] unknown variant",
        );
        rejected(
            &PANEL.replace("kind = \"timeseries\"\n", ""),
            "dashboards[0].panels[0] missing field `kind`",
        );
        rejected(
            &PANEL.replace("metric = \"m\"\n", ""),
            "dashboards[0].panels[0] missing field `metric`",
        );
        rejected(
            &format!("{PANEL}[dashboards.panels.query.attributes]\nk = [1]\n"),
            "dashboards[0].panels[0]",
        );
        let err = parse(&HEAD.replace("6h", "2h")).unwrap_err();
        assert!(err.starts_with("dashboards[0] unknown variant"), "{err}");
    }

    const VARIABLE: &str = "[dashboards.variable]\nattribute = \"deployment.environment\"\nvalues = [\"production\", 3]\n";

    #[test]
    fn a_variable_parses() {
        let found = parse(&format!("{HEAD}{VARIABLE}{PANEL}")).unwrap();
        let variable = found[0].variable.as_ref().unwrap();
        assert_eq!(variable.attribute, "deployment.environment");
        assert_eq!(
            variable.values,
            [Scalar::String("production".into()), Scalar::Int(3)]
        );
        assert_eq!(validate_dashboards(&found), Ok(()));
    }

    #[test]
    fn a_variable_rejects_bad_settings() {
        rejected(
            &format!("{VARIABLE}bogus = 1\n"),
            "dashboards[0] unknown field",
        );
        rejected(
            "[dashboards.variable]\nattribute = \"env\"\n",
            "dashboards[0] missing field `values`",
        );
    }

    #[test]
    fn a_variable_is_validated() {
        let with = |attribute: &str, values: Vec<Scalar>| Dashboard {
            variable: Some(Variable {
                attribute: attribute.into(),
                values,
            }),
            ..dashboard("a", None)
        };
        let s = |v: &str| Scalar::String(v.into());
        assert_eq!(
            refusal(&[with("", vec![s("x")])]),
            "dashboards[0].variable.attribute must not be empty"
        );
        assert_eq!(
            refusal(&[with("env", vec![])]),
            "dashboards[0].variable.values must not be empty"
        );
        assert_eq!(
            refusal(&[with("env", vec![s("x"), s("y"), s("x")])]),
            "dashboards[0].variable.values[2] repeats an earlier entry"
        );
        assert_eq!(
            refusal(&[with("env", vec![Scalar::Double(f64::NAN)])]),
            "dashboards[0].variable.values[0] must be a finite number"
        );
        assert_eq!(
            refusal(&[with("env", vec![s("3"), Scalar::Int(3)])]),
            "dashboards[0].variable.values[1] repeats an earlier entry"
        );
    }

    #[test]
    fn a_panel_cannot_set_the_variable_attribute() {
        let variable = Some(Variable {
            attribute: "env".into(),
            values: vec![Scalar::String("production".into())],
        });
        let attributes = BTreeMap::from([("env".to_string(), Scalar::String("dev".into()))]);
        let mut q = query();
        q.attributes = attributes.clone();
        let mut d = Dashboard {
            variable: variable.clone(),
            ..dashboard("a", Some(q))
        };
        assert_eq!(
            refusal(&[d.clone()]),
            "dashboards[0].panels[0].query.attributes must not set the Variable attribute"
        );
        d.panels = vec![
            Panel::Timeseries(TimeseriesPanel {
                title: None,
                query: query(),
                thresholds: None,
            }),
            Panel::Logs(LogsPanel {
                title: None,
                query: LogPanelQuery {
                    service: None,
                    min_severity: None,
                    text: None,
                    attributes,
                },
            }),
        ];
        assert_eq!(
            refusal(&[d]),
            "dashboards[0].panels[1].query.attributes must not set the Variable attribute"
        );
    }

    #[test]
    fn a_variable_serializes_for_the_api() {
        let d = Dashboard {
            variable: Some(Variable {
                attribute: "env".into(),
                values: vec![
                    Scalar::String("production".into()),
                    Scalar::Int(3),
                    Scalar::Int(9007199254740993),
                    Scalar::Double(1.0),
                ],
            }),
            ..dashboard("a", None)
        };
        assert_eq!(
            serde_json::to_string(&d).unwrap(),
            r#"{"name":"a","title":"T","range":"1h","variable":{"attribute":"env","values":["production",3,9007199254740993,1.0]},"panels":[]}"#
        );
    }

    const LOGS: &str = "[[dashboards.panels]]\nkind = \"logs\"\n";

    #[test]
    fn a_logs_panel_parses() {
        let text = format!(
            "{HEAD}{LOGS}title = \"errors\"\n[dashboards.panels.query]\nservice = \"timonier\"\n\
             min_severity = \"error\"\ntext = \"boom\"\n\
             [dashboards.panels.query.attributes]\n\"http.route\" = \"/api/orders\"\n"
        );
        let found = parse(&text).unwrap();
        let Panel::Logs(panel) = &found[0].panels[0] else {
            panic!("expected a logs Panel");
        };
        assert_eq!(panel.title.as_deref(), Some("errors"));
        assert_eq!(panel.query.service.as_deref(), Some("timonier"));
        assert_eq!(panel.query.min_severity, Some(Severity::Error));
        assert_eq!(panel.query.text.as_deref(), Some("boom"));
        assert_eq!(
            panel.query.attributes,
            BTreeMap::from([(
                "http.route".to_string(),
                Scalar::String("/api/orders".into())
            )])
        );
        assert_eq!(validate_dashboards(&found), Ok(()));
    }

    #[test]
    fn a_minimal_logs_panel_parses() {
        let found = parse(&format!("{HEAD}{LOGS}[dashboards.panels.query]\n")).unwrap();
        let Panel::Logs(panel) = &found[0].panels[0] else {
            panic!("expected a logs Panel");
        };
        assert_eq!(panel.title, None);
        assert_eq!(panel.query.service, None);
        assert_eq!(panel.query.min_severity, None);
        assert_eq!(panel.query.text, None);
        assert!(panel.query.attributes.is_empty());
        assert_eq!(validate_dashboards(&found), Ok(()));
    }

    #[test]
    fn a_logs_panel_rejects_bad_settings() {
        let logs = format!("{LOGS}[dashboards.panels.query]\n");
        for extra in [
            "by = [\"x\"]\n",
            "step_secs = 60\n",
            "metric = \"m\"\n",
            "min_severity = \"loud\"\n",
            "[dashboards.panels.query.attributes]\nk = [1]\n",
        ] {
            rejected(&format!("{logs}{extra}"), "dashboards[0].panels[0]");
        }
    }

    #[test]
    fn a_logs_panel_is_validated() {
        let logs = |title, service| Dashboard {
            panels: vec![Panel::Logs(LogsPanel {
                title,
                query: LogPanelQuery {
                    service,
                    min_severity: None,
                    text: None,
                    attributes: BTreeMap::new(),
                },
            })],
            ..dashboard("a", None)
        };
        assert_eq!(
            refusal(&[logs(Some(String::new()), None)]),
            "dashboards[0].panels[0].title must not be empty"
        );
        assert_eq!(
            refusal(&[logs(None, Some(String::new()))]),
            "dashboards[0].panels[0].query.service must not be empty"
        );
    }

    #[test]
    fn a_logs_panel_serializes_for_the_api() {
        let panel = Panel::Logs(LogsPanel {
            title: None,
            query: LogPanelQuery {
                service: Some("timonier".into()),
                min_severity: Some(Severity::Error),
                text: None,
                attributes: BTreeMap::from([(
                    "http.route".to_string(),
                    Scalar::String("/api/orders".into()),
                )]),
            },
        });
        assert_eq!(
            serde_json::to_string(&panel).unwrap(),
            r#"{"kind":"logs","title":null,"query":{"service":"timonier","min_severity":"error","text":null,"attributes":{"http.route":"/api/orders"}}}"#
        );
    }

    fn dashboard(name: &str, panel: Option<PanelQuery>) -> Dashboard {
        Dashboard {
            name: name.into(),
            title: "T".into(),
            range: TimeRange::Hour1,
            variable: None,
            panels: panel
                .map(|query| {
                    Panel::Timeseries(TimeseriesPanel {
                        title: None,
                        query,
                        thresholds: None,
                    })
                })
                .into_iter()
                .collect(),
        }
    }

    fn query() -> PanelQuery {
        PanelQuery {
            metric: "m".into(),
            aggregation: Aggregation::Sum,
            by: vec![],
            attributes: BTreeMap::new(),
        }
    }

    fn refusal(dashboards: &[Dashboard]) -> String {
        validate_dashboards(dashboards).unwrap_err().to_string()
    }

    #[test]
    fn validation_names_the_setting() {
        assert_eq!(
            refusal(&[dashboard("", None)]),
            "dashboards[0].name must not be empty"
        );
        assert_eq!(
            refusal(&[dashboard("a", None), dashboard("a", None)]),
            "dashboards[1].name is already used by another Dashboard"
        );
        let mut d = dashboard("a", None);
        d.title.clear();
        assert_eq!(refusal(&[d]), "dashboards[0].title must not be empty");
        let mut d = dashboard("a", Some(query()));
        let Panel::Timeseries(p) = &mut d.panels[0] else {
            panic!("expected a timeseries Panel");
        };
        p.title = Some(String::new());
        assert_eq!(
            refusal(&[d]),
            "dashboards[0].panels[0].title must not be empty"
        );
        let mut q = query();
        q.metric.clear();
        assert_eq!(
            refusal(&[dashboard("a", Some(q))]),
            "dashboards[0].panels[0].query.metric must not be empty"
        );
        let mut q = query();
        q.by = vec!["x".into(), "y".into(), "x".into()];
        assert_eq!(
            refusal(&[dashboard("a", Some(q))]),
            "dashboards[0].panels[0].query.by[2] repeats an earlier entry"
        );
    }

    #[test]
    fn a_dashboard_serializes_for_the_api() {
        let mut q = query();
        q.by = vec!["route".into()];
        q.attributes.insert("ok".into(), Scalar::Bool(true));
        assert_eq!(
            serde_json::to_string(&dashboard("a", Some(q))).unwrap(),
            r#"{"name":"a","title":"T","range":"1h","panels":[{"kind":"timeseries","title":null,"query":{"metric":"m","aggregation":"sum","by":["route"],"attributes":{"ok":true}}}]}"#
        );
    }

    #[test]
    fn a_value_panel_parses() {
        let found = parse(&format!("{HEAD}{}", PANEL.replace("timeseries", "value"))).unwrap();
        let Panel::Value(panel) = &found[0].panels[0] else {
            panic!("value")
        };
        assert_eq!(panel.query.metric, "m");
        assert_eq!(panel.query.aggregation, Aggregation::Rate);
        assert_eq!(validate_dashboards(&found), Ok(()));
    }

    #[test]
    fn a_value_panel_is_validated_and_serialized() {
        let mut q = query();
        q.metric.clear();
        let mut d = dashboard("a", None);
        d.panels.push(Panel::Value(TimeseriesPanel {
            title: None,
            query: q,
            thresholds: None,
        }));
        assert_eq!(
            refusal(&[d]),
            "dashboards[0].panels[0].query.metric must not be empty"
        );
        let panel = Panel::Value(TimeseriesPanel {
            title: None,
            query: query(),
            thresholds: None,
        });
        assert_eq!(
            serde_json::to_string(&panel).unwrap(),
            r#"{"kind":"value","title":null,"query":{"metric":"m","aggregation":"sum","by":[],"attributes":{}}}"#
        );
    }

    #[test]
    fn a_value_panel_refuses_unknown_fields() {
        rejected(
            &format!("{}bogus = 1\n", PANEL.replace("timeseries", "value")),
            "dashboards[0].panels[0] unknown field",
        );
    }

    fn value_with(thresholds: &str) -> String {
        format!(
            "{HEAD}{}[dashboards.panels.thresholds]\n{thresholds}",
            PANEL.replace("timeseries", "value")
        )
    }

    fn thresholds_of(text: &str) -> Thresholds {
        let found = parse(text).unwrap();
        assert_eq!(validate_dashboards(&found), Ok(()));
        let Panel::Value(panel) = &found[0].panels[0] else {
            panic!("value")
        };
        panel.thresholds.clone().unwrap()
    }

    fn threshold_refusal(text: &str) -> String {
        refusal(&parse(text).unwrap())
    }

    #[test]
    fn thresholds_parse_and_validate() {
        let found = thresholds_of(&value_with("critical = 1\nwarn = 0.5\n"));
        assert_eq!(found.warn, Some(0.5));
        assert_eq!(found.critical, Some(1.0));
        assert_eq!(found.worse, Worse::Higher);
        let found = thresholds_of(&value_with("warn = 20\ncritical = 5\nworse = \"lower\"\n"));
        assert_eq!(found.worse, Worse::Lower);
        assert_eq!(thresholds_of(&value_with("warn = 1\n")).critical, None);
        assert_eq!(thresholds_of(&value_with("critical = 1\n")).warn, None);
    }

    #[test]
    fn thresholds_are_refused_when_wrong() {
        let on_timeseries = format!("{HEAD}{PANEL}[dashboards.panels.thresholds]\nwarn = 1\n");
        assert_eq!(
            threshold_refusal(&on_timeseries),
            "dashboards[0].panels[0].thresholds are only allowed on value panels"
        );
        assert_eq!(
            threshold_refusal(&value_with("")),
            "dashboards[0].panels[0].thresholds need warn or critical"
        );
        assert_eq!(
            threshold_refusal(&value_with("warn = nan\n")),
            "dashboards[0].panels[0].thresholds.warn must be a finite number"
        );
        assert_eq!(
            threshold_refusal(&value_with("critical = inf\n")),
            "dashboards[0].panels[0].thresholds.critical must be a finite number"
        );
        for limits in ["warn = 2\ncritical = 1\n", "warn = 1\ncritical = 1\n"] {
            assert_eq!(
                threshold_refusal(&value_with(limits)),
                "dashboards[0].panels[0].thresholds.warn must be below critical when higher is worse"
            );
        }
        for limits in ["warn = 1\ncritical = 2\n", "warn = 1\ncritical = 1\n"] {
            assert_eq!(
                threshold_refusal(&value_with(&format!("{limits}worse = \"lower\"\n"))),
                "dashboards[0].panels[0].thresholds.warn must be above critical when lower is worse"
            );
        }
    }

    #[test]
    fn thresholds_refuse_bad_serde_input() {
        let err = parse(&value_with("warn = 1\nbogus = 1\n")).unwrap_err();
        assert!(
            err.starts_with("dashboards[0].panels[0] unknown field"),
            "{err}"
        );
        let err = parse(&value_with("warn = 1\nworse = \"sideways\"\n")).unwrap_err();
        assert!(
            err.starts_with("dashboards[0].panels[0] unknown variant"),
            "{err}"
        );
    }

    #[test]
    fn thresholds_serialize_with_defaults_filled_in() {
        let mut panel = TimeseriesPanel {
            title: None,
            query: query(),
            thresholds: Some(thresholds_of(&value_with("warn = 0.5\n"))),
        };
        let json = serde_json::to_string(&Panel::Value(panel.clone())).unwrap();
        assert!(
            json.ends_with(r#""thresholds":{"warn":0.5,"critical":null,"worse":"higher"}}"#),
            "{json}"
        );
        panel.thresholds = None;
        assert!(
            !serde_json::to_string(&Panel::Value(panel))
                .unwrap()
                .contains("thresholds")
        );
    }
}
