use std::fmt::Write;
use std::fs;
use std::path::Path;

use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub ingest: tinyobserve_telemetry_otlp::Config,
    pub storage: tinyobserve_telemetry_sqlite::Config,
    pub api: Option<tinyobserve_telemetry_api::Config>,
    #[serde(default)]
    pub telemetry: tinyobserve_telemetry::Config,
    #[serde(default)]
    pub alerting: tinyobserve_alerting::Config,
    #[serde(default, deserialize_with = "tinyobserve_telemetry::dashboards")]
    pub dashboards: Vec<tinyobserve_telemetry::Dashboard>,
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = fs::read_to_string(path)
            .map_err(|err| anyhow::anyhow!("cannot read {}: {err}", path.display()))?;
        let mut config = Self::parse(&text)?;
        let files = dashboard_files(path, &config.dashboards)?;
        config.dashboards.extend(files);
        Ok(config)
    }

    pub fn parse(text: &str) -> anyhow::Result<Self> {
        Self::parse_with_env(text, |name| std::env::var(name).ok())
    }

    pub fn parse_with_env(
        text: &str,
        env: impl Fn(&str) -> Option<String>,
    ) -> anyhow::Result<Self> {
        let config: Self = toml::from_str(text).map_err(|err| parse_error(text, err))?;
        config.ingest.validate()?;
        config.telemetry.validate()?;
        config.alerting.validate(env)?;
        tinyobserve_telemetry::validate_dashboards(&config.dashboards)?;
        refuse_example_tokens("ingest", &config.ingest.tokens)?;
        if let Some(api) = &config.api {
            api.validate()?;
            refuse_example_tokens("api", &api.tokens)?;
            if api
                .tokens
                .iter()
                .any(|token| config.ingest.tokens.contains(token))
            {
                anyhow::bail!("api.tokens must not reuse an ingest token");
            }
        }
        Ok(config)
    }
}

/// Reads `dashboards/*.toml` next to the config file, in file name order.
/// The file stem is the Dashboard name. A file that cannot be read is logged and skipped.
fn dashboard_files(
    config_path: &Path,
    existing: &[tinyobserve_telemetry::Dashboard],
) -> anyhow::Result<Vec<tinyobserve_telemetry::Dashboard>> {
    let dir = config_path.with_file_name("dashboards");
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => anyhow::bail!("cannot read {}: {err}", dir.display()),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry
            .map_err(|err| anyhow::anyhow!("cannot read {}: {err}", dir.display()))?
            .path();
        // An entry that cannot be stat'ed is kept so the read below reports it.
        if path.extension().is_none_or(|ext| ext != "toml")
            || fs::metadata(&path).is_ok_and(|meta| !meta.is_file())
        {
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            if let Err(err) = fs::File::open(&path) {
                eprintln!(
                    "error: cannot read dashboard {}, skipping it: {err}",
                    path.display()
                );
                continue;
            }
            anyhow::bail!("{}: file name is not valid UTF-8", path.display());
        };
        if !name.starts_with('.') {
            paths.push(path);
        }
    }
    paths.sort();
    let mut found: Vec<tinyobserve_telemetry::Dashboard> = Vec::new();
    for path in paths {
        let shown = path.display();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() != std::io::ErrorKind::InvalidData => {
                eprintln!("error: cannot read dashboard {shown}, skipping it: {err}");
                continue;
            }
            Err(err) => anyhow::bail!("cannot read {shown}: {err}"),
        };
        let file: tinyobserve_telemetry::DashboardFile = toml::from_str(&text)
            .map_err(|err| anyhow::anyhow!("{shown}: {}", parse_error(&text, err)))?;
        let stem = path.file_stem().and_then(|stem| stem.to_str());
        let dashboard = file.named(stem.unwrap_or_default().to_string());
        if let Some(i) = existing.iter().position(|d| d.name == dashboard.name) {
            anyhow::bail!(
                "{shown}: name is already used by dashboards[{i}].name in {}",
                config_path.display()
            );
        }
        tinyobserve_telemetry::validate_dashboards(std::slice::from_ref(&dashboard))
            .map_err(|err| anyhow::anyhow!("{shown}: {} {}", err.field(), err.problem()))?;
        found.push(dashboard);
    }
    Ok(found)
}

/// Tokens shipped in deploy/config.example.toml, refused at startup.
const EXAMPLE_TOKENS: [&str; 2] = ["replace-with-ingest-token", "replace-with-api-token"];

fn refuse_example_tokens(section: &str, tokens: &[String]) -> anyhow::Result<()> {
    if let Some(index) = tokens
        .iter()
        .position(|token| EXAMPLE_TOKENS.contains(&token.as_str()))
    {
        anyhow::bail!(
            "{section}.tokens[{index}] is the example token from config.example.toml, replace it with your own secret"
        );
    }
    Ok(())
}

/// toml errors echo the offending line or value, which may be a token, so
/// only the line number, a fixed reason and a setting name are reported.
fn parse_error(text: &str, err: toml::de::Error) -> anyhow::Error {
    let line = err
        .span()
        .map(|span| text[..span.start.min(text.len())].matches('\n').count());
    // The alerting deserializer prefixes its messages with a path built from
    // the index; the rest of the message may hold a value and is dropped.
    let path = err
        .message()
        .split_whitespace()
        .next()
        .map(|first| first.trim_end_matches([':', ',']))
        .filter(|first| {
            (first.starts_with("alerting.")
                || first.starts_with("dashboards[")
                || first.starts_with("panels["))
                && first
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '[' | ']'))
        });
    let rest = err.message();
    let rest = path.map_or(rest, |path| {
        rest.trim_start()
            .strip_prefix(path)
            .unwrap_or(rest)
            .trim_start_matches([':', ',', ' '])
    });
    // Only fixed phrases are emitted, except a vetted field name.
    let reason = if let Some(after) = rest.strip_prefix("missing field") {
        // A nested error carries extra context lines after the field name.
        match after
            .lines()
            .next()
            .unwrap_or_default()
            .trim()
            .strip_prefix('`')
            .and_then(|name| name.strip_suffix('`'))
            .filter(|name| {
                !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
            }) {
            Some(name) => format!("missing setting `{name}`"),
            None => "missing setting".to_string(),
        }
    } else if rest.trim()
        == "does not apply to log Monitors, which count 0 when no line matches: remove it"
    {
        "no_data does not apply to log Monitors, which count 0 when no line matches: remove it"
            .to_string()
    } else if rest.contains(tinyobserve_telemetry::QUANTILE_RANGE) {
        tinyobserve_telemetry::QUANTILE_RANGE.to_string()
    } else if rest.starts_with("unknown field") {
        "unknown setting".to_string()
    } else if rest.starts_with("unknown variant") {
        "unknown value".to_string()
    } else if rest.starts_with("invalid type") {
        "wrong type".to_string()
    } else if rest.starts_with("invalid value") || rest.starts_with("invalid length") {
        "invalid value".to_string()
    } else {
        "syntax error or invalid value".to_string()
    };
    // A multi-line value puts the error below the line that owns the key.
    let key = line
        .and_then(|line| {
            text.lines()
                .take(line + 1)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .take_while(|source| !source.trim_start().starts_with('['))
                .find_map(|source| source.split_once('='))
        })
        .map(|(key, _)| key.trim())
        .filter(|key| {
            !key.is_empty()
                && key
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
        });
    // A header line is never split on '=', so a value inside it cannot leak.
    let section = line
        .and_then(|line| text.lines().nth(line))
        .map(str::trim)
        .and_then(|source| source.strip_prefix('['))
        .and_then(|header| header.trim_start_matches('[').split(']').next())
        .map(str::trim)
        .filter(|name| {
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
        });
    let mut message = match line {
        Some(line) => format!("invalid config at line {}: {reason}", line + 1),
        None => format!("invalid config: {reason}"),
    };
    if let Some(setting) = path.or(key) {
        let _ = write!(message, " (setting `{setting}`)");
    } else if let Some(section) = section {
        let _ = write!(message, " (section `{section}`)");
    }
    anyhow::anyhow!(message)
}

#[cfg(test)]
mod tests {
    use std::ops::Deref;
    use std::path::PathBuf;

    use super::*;

    fn config(tokens: &str) -> Config {
        Config::parse(&format!(
            "[ingest]\ntokens = {tokens}\n[storage]\ndata_dir = \"/data\""
        ))
        .unwrap()
    }

    fn parse_err(text: &str) -> String {
        Config::parse(text).unwrap_err().to_string()
    }

    const DASHBOARD: &str = "[ingest]\ntokens = [\"t\"]\n[storage]\ndata_dir = \"/d\"\n[[dashboards]]\nname = \"a\"\ntitle = \"A\"\nrange = \"1h\"\n[[dashboards.panels]]\nkind = \"timeseries\"\n[dashboards.panels.query]\nmetric = \"m\"\naggregation = \"sum\"\n";

    #[test]
    fn no_dashboards_is_an_empty_list() {
        assert!(config("[\"t\"]").dashboards.is_empty());
    }

    #[test]
    fn a_dashboard_error_names_the_panel() {
        for text in [
            DASHBOARD.replace(
                "[dashboards.panels.query]",
                "[dashboards.panels.query]\nbogus = 1",
            ),
            DASHBOARD.replace("sum", "median"),
            DASHBOARD.replace("metric = \"m\"\n", ""),
        ] {
            let err = parse_err(&text);
            assert!(err.contains("dashboards[0].panels[0]"), "{err}");
        }
    }

    #[test]
    fn a_duplicate_dashboard_name_names_the_setting() {
        let text =
            format!("{DASHBOARD}[[dashboards]]\nname = \"a\"\ntitle = \"B\"\nrange = \"1h\"\n");
        assert!(parse_err(&text).contains("dashboards[1].name"));
    }

    #[test]
    fn a_panel_that_sets_the_variable_attribute_is_refused() {
        let text = DASHBOARD
            .replace(
                "[[dashboards.panels]]",
                "[dashboards.variable]\nattribute = \"env\"\nvalues = [\"production\"]\n[[dashboards.panels]]",
            )
            + "[dashboards.panels.query.attributes]\nenv = \"dev\"\n";
        assert!(parse_err(&text).contains("dashboards[0].panels[0].query.attributes"));
    }

    #[test]
    fn syntax_error_hides_the_token() {
        let err = parse_err("[ingest]\ntokens = [\"secret-abc\" \"x\"]");
        assert!(err.contains("line 2") && err.contains("tokens"), "{err}");
        assert!(!err.contains("secret-abc"), "{err}");
    }

    #[test]
    fn type_error_hides_the_token() {
        let err = parse_err("[ingest]\ntokens = \"secret-abc\"\n[storage]\ndata_dir = \"/d\"");
        assert!(err.contains("line 2") && err.contains("tokens"), "{err}");
        assert!(!err.contains("secret-abc"), "{err}");
    }

    #[test]
    fn line_without_key_hides_the_token() {
        let err = parse_err("[ingest]\nsecret-abc");
        assert!(err.contains("line 2"), "{err}");
        assert!(!err.contains("secret-abc"), "{err}");
    }

    #[test]
    fn multiline_array_names_the_owning_key() {
        let err = parse_err("[ingest]\ntokens = [\n  \"secret\" \"x\"\n]");
        assert!(err.contains("line 3") && err.contains("`tokens`"), "{err}");
        assert!(!err.contains("secret"), "{err}");
    }

    #[test]
    fn crlf_and_multibyte_text_keep_the_line_number() {
        let err = parse_err("# caf\u{e9}\r\n[ingest]\r\ntokens = [\"secret\" \"x\"]\r\n");
        assert!(err.contains("line 3") && err.contains("`tokens`"), "{err}");
        assert!(!err.contains("secret"), "{err}");
    }

    #[test]
    fn unknown_section_names_the_section_and_hides_values() {
        let base = "[ingest]\ntokens = [\"a\"]\n[storage]\ndata_dir = \"/d\"\n";
        let err = parse_err(&format!("{base}[extra]\nsecret = \"secret-abc\""));
        assert!(
            err.starts_with("invalid config at line 5: unknown setting (section `extra`)"),
            "{err}"
        );
        assert!(!err.contains("secret"), "{err}");
        let err = parse_err(&format!("{base}[a = secret-abc]"));
        assert!(err.contains("line 5"), "{err}");
        assert!(!err.contains("secret-abc"), "{err}");
        let err = parse_err("[ingest.extra]\ntokens = [\"a\"]");
        assert!(err.contains("(section `ingest.extra`)"), "{err}");
    }

    #[test]
    fn reasons_are_fixed_phrases() {
        let err = parse_err("[ingest]\ntokens = [\"a\"]");
        assert!(err.contains("missing setting `storage`"), "{err}");
        let err = parse_err("[ingest]\ntokens = [\"a\"]\n[storage]");
        assert!(err.contains("missing setting `data_dir`"), "{err}");
        let err = parse_err("[ingest]\ntokens = [\"a\"]\nextra = 1\n[storage]\ndata_dir = \"/d\"");
        assert!(
            err.contains("unknown setting") && err.contains("line 3"),
            "{err}"
        );
        assert!(err.contains("`extra`"), "{err}");
        let err = parse_err("[ingest]\ntokens = [\"secret-abc\" \"x\"]");
        assert!(err.contains("syntax error or invalid value"), "{err}");
        let err = parse_err("[ingest]\ntokens = \"secret-abc\"\n[storage]\ndata_dir = \"/d\"");
        assert!(err.contains("wrong type"), "{err}");
    }

    #[test]
    fn defaults_apply() {
        let config = config("[\"a\"]");
        assert_eq!(config.ingest.listen, "127.0.0.1:4318".parse().unwrap());
        assert_eq!(config.storage.data_dir, PathBuf::from("/data"));
        assert_eq!(config.ingest.read_timeout_secs, 10);
    }

    #[test]
    fn zero_read_timeout_is_refused() {
        let text =
            "[ingest]\ntokens = [\"a\"]\nread_timeout_secs = 0\n[storage]\ndata_dir = \"/d\"";
        assert!(parse_err(text).contains("at least 1"));
    }

    #[test]
    fn unknown_key_is_refused() {
        let text = "extra = 1\n[ingest]\ntokens = [\"a\"]\n[storage]\ndata_dir = \"/d\"";
        assert!(Config::parse(text).is_err());
    }

    #[test]
    fn unknown_ingest_key_is_refused() {
        let text = "[ingest]\ntokens = [\"a\"]\nextra = 1\n[storage]\ndata_dir = \"/d\"";
        assert!(Config::parse(text).is_err());
    }

    #[test]
    fn unknown_storage_key_is_refused() {
        let text = "[ingest]\ntokens = [\"a\"]\n[storage]\ndata_dir = \"/d\"\nextra = 1";
        assert!(Config::parse(text).is_err());
    }

    #[test]
    fn unknown_section_is_refused() {
        let text = "[ingest]\ntokens = [\"a\"]\n[storage]\ndata_dir = \"/d\"\n[extra]\nx = 1";
        assert!(Config::parse(text).is_err());
    }

    #[test]
    fn missing_storage_section_is_refused() {
        assert!(Config::parse("[ingest]\ntokens = [\"a\"]").is_err());
    }

    #[test]
    fn empty_token_list_is_refused() {
        let text = "[ingest]\ntokens = []\n[storage]\ndata_dir = \"/d\"";
        assert!(parse_err(text).contains("at least one token"));
    }

    #[test]
    fn empty_token_is_refused() {
        let text = "[ingest]\ntokens = [\"a\", \"\"]\n[storage]\ndata_dir = \"/d\"";
        assert!(parse_err(text).contains("empty token"));
    }

    fn with_api(api: &str) -> String {
        format!("[ingest]\ntokens = [\"a\"]\n[storage]\ndata_dir = \"/d\"\n[api]\n{api}")
    }

    #[test]
    fn api_section_is_optional() {
        assert!(config("[\"a\"]").api.is_none());
    }

    #[test]
    fn api_defaults_apply() {
        let api = Config::parse(&with_api("tokens = [\"r\"]"))
            .unwrap()
            .api
            .unwrap();
        assert_eq!(api.listen, "127.0.0.1:8080".parse().unwrap());
        assert_eq!(api.read_timeout_secs, 10);
        assert_eq!(api.search_timeout_secs, 10);
    }

    const EXAMPLE: &str = include_str!("../../../deploy/config.example.toml");

    #[test]
    fn example_config_is_refused_as_is() {
        assert!(parse_err(EXAMPLE).contains("ingest.tokens[0]"));
    }

    #[test]
    fn example_token_is_refused_with_its_index() {
        let text =
            "[ingest]\ntokens = [\"a\", \"replace-with-api-token\"]\n[storage]\ndata_dir = \"/d\"";
        assert!(parse_err(text).contains("ingest.tokens[1]"));
    }

    #[test]
    fn example_token_in_both_sections_reports_the_example_error() {
        let text = "[ingest]\ntokens = [\"replace-with-api-token\"]\n[storage]\ndata_dir = \"/d\"\n[api]\ntokens = [\"replace-with-api-token\"]";
        assert!(parse_err(text).contains("ingest.tokens[0]"));
    }

    #[test]
    fn example_api_token_is_refused() {
        let message = parse_err(&with_api("tokens = [\"r\", \"replace-with-api-token\"]"));
        assert!(message.contains("api.tokens[1]"), "{message}");
    }

    #[test]
    fn example_tokens_list_matches_the_example_file() {
        let table: toml::Table = toml::from_str(EXAMPLE).unwrap();
        let mut found: Vec<&str> = ["ingest", "api"]
            .iter()
            .flat_map(|section| table[*section]["tokens"].as_array().unwrap())
            .map(|token| token.as_str().unwrap())
            .collect();
        found.sort_unstable();
        let mut listed = EXAMPLE_TOKENS.to_vec();
        listed.sort_unstable();
        assert_eq!(found, listed);
    }

    const CONTAINER: &str = include_str!("../../../deploy/config.container.toml");

    #[test]
    fn container_config_parses() {
        let config = Config::parse(&CONTAINER.replace("replace-with-", "own-")).unwrap();
        assert_eq!(
            config.storage.data_dir,
            PathBuf::from("/var/lib/tinyobserve")
        );
        assert_eq!(config.ingest.listen, "0.0.0.0:4318".parse().unwrap());
        assert_eq!(config.api.unwrap().listen, "0.0.0.0:8080".parse().unwrap());
    }

    #[test]
    fn example_config_parses() {
        let config = Config::parse(&EXAMPLE.replace("replace-with-", "own-")).unwrap();
        assert_eq!(
            config.storage.data_dir,
            PathBuf::from("/var/lib/tinyobserve")
        );
        assert!(config.api.is_some());
        let telemetry = &config.telemetry;
        assert_eq!(telemetry.logs_retention_days, 7);
        assert_eq!(telemetry.metrics_retention_days, 30);
        assert_eq!(telemetry.traces_retention_days, 7);
    }

    fn with_telemetry(body: &str) -> String {
        format!("[ingest]\ntokens = [\"a\"]\n[storage]\ndata_dir = \"/d\"\n[telemetry]\n{body}")
    }

    #[test]
    fn zero_disk_cap_is_refused() {
        let text = with_telemetry("disk_cap_percent = 0");
        assert!(parse_err(&text).contains("telemetry.disk_cap_percent"));
    }

    #[test]
    fn omitted_disk_cap_defaults_to_80() {
        let telemetry = Config::parse(&with_telemetry("metrics_retention_days = 90"))
            .unwrap()
            .telemetry;
        assert_eq!(telemetry.disk_cap_percent, 80);
    }

    #[test]
    fn missing_telemetry_section_gives_defaults() {
        assert_eq!(
            config("[\"a\"]").telemetry,
            tinyobserve_telemetry::Config::default()
        );
    }

    #[test]
    fn partial_telemetry_section_fills_defaults() {
        let telemetry = Config::parse(&with_telemetry("metrics_retention_days = 90"))
            .unwrap()
            .telemetry;
        assert_eq!(telemetry.logs_retention_days, 7);
        assert_eq!(telemetry.metrics_retention_days, 90);
        assert_eq!(telemetry.traces_retention_days, 7);
    }

    #[test]
    fn zero_retention_is_refused_naming_the_key() {
        let message = parse_err(&with_telemetry("traces_retention_days = 0"));
        assert!(message.contains("telemetry.traces_retention_days"));
    }

    #[test]
    fn negative_retention_is_refused() {
        assert!(Config::parse(&with_telemetry("logs_retention_days = -1")).is_err());
    }

    #[test]
    fn unknown_telemetry_key_is_refused() {
        assert!(Config::parse(&with_telemetry("extra = 1")).is_err());
    }

    #[test]
    fn api_token_reused_from_ingest_is_refused() {
        let message = parse_err(&with_api("tokens = [\"r\", \"a\"]"));
        assert_eq!(message, "api.tokens must not reuse an ingest token");
    }

    #[test]
    fn invalid_api_section_reports_its_own_error_first() {
        let message = parse_err(&with_api("tokens = []"));
        assert!(message.contains("api.tokens must list at least one token"));
        let message = parse_err(&with_api("tokens = [\"\", \"a\"]"));
        assert!(message.contains("api.tokens must not contain an empty token"));
    }

    #[test]
    fn zero_search_timeout_is_refused() {
        let message = parse_err(&with_api("tokens = [\"r\"]\nsearch_timeout_secs = 0"));
        assert!(message.contains("api.search_timeout_secs"));
    }

    #[test]
    fn unknown_api_key_is_refused() {
        assert!(Config::parse(&with_api("tokens = [\"r\"]\nextra = 1")).is_err());
    }

    #[test]
    fn old_flat_keys_are_unknown_keys() {
        let err = parse_err("ingest_tokens = [\"secret-abc\"]\nlisten = \"127.0.0.1:0\"\n");
        assert_eq!(
            err,
            "invalid config at line 1: unknown setting (setting `ingest_tokens`)"
        );
    }

    fn with_alerting(body: &str) -> String {
        format!("[ingest]\ntokens = [\"a\"]\n[storage]\ndata_dir = \"/d\"\n[alerting]\n{body}")
    }

    #[test]
    fn missing_alerting_section_gives_defaults() {
        assert_eq!(
            config("[\"a\"]").alerting,
            tinyobserve_alerting::Config::default()
        );
    }

    #[test]
    fn unknown_alerting_key_is_refused() {
        assert!(Config::parse(&with_alerting("extra = 1")).is_err());
    }

    #[test]
    fn unknown_connector_reference_is_refused() {
        let text = with_alerting(
            "[[alerting.monitors]]\nname = \"m\"\ninterval_secs = 60\nconnectors = [\"nope\"]\ncondition = { comparison = \">\", threshold = 1 }\nquery = { metric = \"x\", aggregation = \"avg\", step_secs = 60 }",
        );
        assert!(parse_err(&text).contains("alerting.monitors[0].connectors[0]"));
    }

    #[test]
    fn no_data_on_a_log_monitor_keeps_its_reason() {
        let text = with_alerting(
            "[[alerting.monitors]]\nname = \"m\"\ninterval_secs = 60\nno_data = false\ncondition = { comparison = \">\", threshold = 1 }\nquery = { signal = \"logs\", step_secs = 60 }",
        );
        let err = parse_err(&text);
        assert!(
            err.ends_with(
                ": no_data does not apply to log Monitors, which count 0 when no line matches: remove it (setting `alerting.monitors[0].no_data`)"
            ),
            "{err}"
        );
    }

    #[test]
    fn unknown_connector_key_and_type_name_the_setting() {
        let entry =
            "[[alerting.connectors]]\nname = \"c\"\nserver = \"https://ntfy.sh\"\ntopic = \"t\"\n";
        let key = parse_err(&with_alerting(&format!("{entry}extra = 1")));
        assert!(
            key.contains("line ") && key.contains("`alerting.connectors[0]`"),
            "{key}"
        );
        let kind = parse_err(&with_alerting(&format!("{entry}type = \"secret-abc\"")));
        assert!(
            kind.contains("line ") && kind.contains("`alerting.connectors[0]`"),
            "{kind}"
        );
        assert!(!kind.contains("secret-abc"), "{kind}");
    }

    #[test]
    fn a_webhook_connector_parses_and_bad_ones_name_the_setting() {
        let entry = |extra: &str| {
            with_alerting(&format!(
                "[[alerting.connectors]]\ntype = \"webhook\"\nname = \"h\"\n{extra}"
            ))
        };
        let good = Config::parse(&entry("url = \"https://hook.example/x?y=1\"")).unwrap();
        assert_eq!(good.alerting.connectors[0].name(), "h");
        let cases = [
            ("missing url", String::new()),
            (
                "topic",
                "url = \"https://hook.example\"\ntopic = \"t\"".into(),
            ),
            (
                "unknown key",
                "url = \"https://hook.example\"\nextra = 1".into(),
            ),
        ];
        for (label, extra) in cases {
            let message = parse_err(&entry(&extra));
            assert!(
                message.contains("`alerting.connectors[0]`"),
                "{label}: {message}"
            );
        }
        for url in [
            "hook.example",
            "ftp://hook.example",
            "https://user:pw@hook.example",
            "https://hook.example:bad",
        ] {
            let message = parse_err(&entry(&format!("url = \"{url}\"")));
            assert!(
                message.contains("alerting.connectors[0].url "),
                "{url}: {message}"
            );
            assert!(
                !message.contains(url) && !message.contains("pw"),
                "{message}"
            );
        }
    }

    #[test]
    fn missing_token_env_is_refused() {
        let text = with_alerting(
            "[[alerting.connectors]]\nname = \"c\"\nserver = \"https://ntfy.sh\"\ntopic = \"t\"\ntoken_env = \"NTFY_TOKEN\"",
        );
        let message = Config::parse_with_env(&text, |_| None)
            .unwrap_err()
            .to_string();
        assert!(
            message.contains("alerting.connectors[0].token_env"),
            "{message}"
        );
    }

    #[test]
    fn debug_output_hides_every_secret() {
        let text = "[ingest]\ntokens = [\"ingest-secret-a1\"]\n[storage]\ndata_dir = \"/d\"\n\
            [api]\ntokens = [\"api-secret-b2\"]\n[alerting]\n\
            [[alerting.connectors]]\nname = \"c\"\nserver = \"https://ntfy.sh\"\ntopic = \"t\"\ntoken_env = \"ENV_SECRET_C3\"";
        let config = Config::parse_with_env(text, |_| Some("secret".into())).unwrap();
        for shown in [format!("{config:?}"), format!("{config:#?}")] {
            for secret in ["ingest-secret-a1", "api-secret-b2", "ENV_SECRET_C3"] {
                assert!(!shown.contains(secret), "{secret} leaked");
            }
            assert!(shown.contains("redacted"));
        }
    }

    #[test]
    fn example_uncommented_parses() {
        let text: String = EXAMPLE
            .replace("replace-with-", "own-")
            .lines()
            .map(|line| match line.strip_prefix('#') {
                Some(rest) if !rest.starts_with(' ') => rest,
                _ => line,
            })
            .collect::<Vec<_>>()
            .join("\n");
        let env = |name: &str| (name == "NTFY_TOKEN").then(|| "secret".to_string());
        let config = Config::parse_with_env(&text, env).unwrap();
        assert_eq!(config.alerting.monitors.len(), 1);
        assert_eq!(config.alerting.connectors.len(), 1);
        assert_eq!(config.dashboards.len(), 1);
    }

    const FILE: &str = "title = \"A\"\nrange = \"1h\"\n[[panels]]\nkind = \"timeseries\"\n[panels.query]\nmetric = \"m\"\naggregation = \"sum\"\n";

    struct Tree(PathBuf);

    impl Deref for Tree {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            // Removes the whole test tree, not just the config file.
            let _ = fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    /// Writes `<temp>/<test>-<pid>/config.toml` with a Dashboard named `cfg`, and `files` in the `dashboards` directory beside it.
    /// The tree is removed when the returned value drops.
    fn setup(test: &str, files: &[(&str, &str)]) -> Tree {
        let root = std::env::temp_dir().join(format!("{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let path = Tree(root.join("config.toml"));
        let dir = root.join("dashboards");
        fs::create_dir_all(dir.join("sub.toml")).unwrap();
        for (name, text) in files {
            fs::write(dir.join(name), text).unwrap();
        }
        fs::write(&*path, DASHBOARD.replace("name = \"a\"", "name = \"cfg\"")).unwrap();
        path
    }

    fn load_err(path: &Path) -> String {
        Config::load(path).unwrap_err().to_string()
    }

    #[test]
    fn a_missing_dashboards_dir_adds_nothing() {
        let path = setup("dash-missing", &[]);
        fs::remove_dir_all(path.with_file_name("dashboards")).unwrap();
        assert_eq!(Config::load(&path).unwrap().dashboards.len(), 1);
    }

    #[test]
    fn an_empty_dashboards_dir_adds_nothing() {
        let path = setup("dash-empty", &[]);
        assert_eq!(Config::load(&path).unwrap().dashboards.len(), 1);
    }

    #[test]
    fn files_load_after_the_config_ones_and_others_are_ignored() {
        let path = setup(
            "dash-order",
            &[
                ("b.toml", FILE),
                ("a.toml", FILE),
                ("notes.md", "junk"),
                ("a.toml.bak", "junk"),
                (".hidden.toml", "junk"),
            ],
        );
        let names: Vec<_> = Config::load(&path)
            .unwrap()
            .dashboards
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert_eq!(names, ["cfg", "a", "b"]);
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_file_is_skipped_and_the_others_load() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let path = setup(
            "dash-unreadable",
            &[("a.toml", FILE), ("b.toml", FILE), ("c.toml", FILE)],
        );
        let dir = path.with_file_name("dashboards");
        symlink(dir.join("missing-target"), dir.join("gone.toml")).unwrap();
        let b = dir.join("b.toml");
        fs::set_permissions(&b, fs::Permissions::from_mode(0o000)).unwrap();
        let readable = fs::read(&b).is_ok();
        let names: Vec<_> = Config::load(&path)
            .unwrap()
            .dashboards
            .into_iter()
            .map(|d| d.name)
            .collect();
        if readable {
            assert_eq!(names, ["cfg", "a", "b", "c"]);
        } else {
            assert_eq!(names, ["cfg", "a", "c"]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_file_without_the_toml_extension_is_ignored() {
        use std::os::unix::ffi::OsStrExt;

        let path = setup("dash-non-utf8", &[]);
        let name = std::ffi::OsStr::from_bytes(b"\xff.bak");
        // macOS refuses such names, so the test only checks anything on Linux.
        if fs::write(path.with_file_name("dashboards").join(name), "junk").is_err() {
            return;
        }
        assert_eq!(Config::load(&path).unwrap().dashboards.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_non_utf8_file_is_skipped() {
        use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};

        let path = setup("dash-non-utf8-locked", &[]);
        let file = path
            .with_file_name("dashboards")
            .join(std::ffi::OsStr::from_bytes(b"\xfe.toml"));
        if fs::write(&file, FILE).is_err() {
            return;
        }
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
        // Root can still read the file, and its name is then an error.
        if fs::File::open(&file).is_err() {
            assert_eq!(Config::load(&path).unwrap().dashboards.len(), 1);
        }
    }

    #[test]
    fn a_name_key_in_a_file_is_refused() {
        let path = setup("dash-name", &[("x.toml", &format!("name = \"x\"\n{FILE}"))]);
        let err = load_err(&path);
        assert!(err.contains("x.toml"), "{err}");
        assert!(err.contains("setting `name`"), "{err}");
    }

    #[test]
    fn a_wrapper_in_a_file_is_refused() {
        let path = setup(
            "dash-wrapper",
            &[("x.toml", &format!("[[dashboards]]\n{FILE}"))],
        );
        assert!(load_err(&path).contains("x.toml"));
    }

    #[test]
    fn a_name_used_in_config_names_both_places() {
        let path = setup("dash-dup", &[("cfg.toml", FILE)]);
        let err = load_err(&path);
        assert!(err.contains("cfg.toml"), "{err}");
        assert!(err.contains("dashboards[0].name"), "{err}");
        assert!(err.contains("config.toml"), "{err}");
    }

    #[test]
    fn a_file_setting_error_has_no_dashboards_prefix() {
        let path = setup(
            "dash-metric",
            &[("x.toml", &FILE.replace("metric = \"m\"", "metric = \"\""))],
        );
        let err = load_err(&path);
        let file = path.with_file_name("dashboards").join("x.toml");
        assert_eq!(
            err,
            format!(
                "{}: panels[0].query.metric must not be empty",
                file.display()
            )
        );
    }

    #[test]
    fn a_syntax_error_names_the_file_and_line_but_not_the_value() {
        let path = setup(
            "dash-syntax",
            &[("x.toml", "title = \"secret-abc\" \"x\"\n")],
        );
        let err = load_err(&path);
        assert!(err.contains("x.toml"), "{err}");
        assert!(err.contains("line 1"), "{err}");
        assert!(!err.contains("secret-abc"), "{err}");
    }
}
