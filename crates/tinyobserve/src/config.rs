use std::fs;
use std::path::Path;

use serde::Deserialize;

pub type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub ingest: tinyobserve_telemetry_otlp::Config,
    pub storage: tinyobserve_telemetry_sqlite::Config,
}

const MOVED_KEYS: [(&str, &str, &str); 4] = [
    ("listen", "ingest.listen", "ingest"),
    ("ingest_tokens", "ingest.tokens", "ingest"),
    ("read_timeout_secs", "ingest.read_timeout_secs", "ingest"),
    ("data_dir", "storage.data_dir", "storage"),
];

impl Config {
    pub fn load(path: &Path) -> Result<Self, Error> {
        let text = fs::read_to_string(path)
            .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self, Error> {
        let table: toml::Table = toml::from_str(text)?;
        for (old, new, section) in MOVED_KEYS {
            if table.contains_key(old) {
                return Err(
                    format!("`{old}` moved: set `{new}` in the [{section}] section").into(),
                );
            }
        }
        let config: Config = toml::from_str(text)?;
        config.ingest.validate()?;
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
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

    #[test]
    fn legacy_listen_names_its_new_place() {
        assert_eq!(
            parse_err("listen = \"127.0.0.1:1\""),
            "`listen` moved: set `ingest.listen` in the [ingest] section"
        );
    }

    #[test]
    fn legacy_ingest_tokens_names_its_new_place() {
        assert_eq!(
            parse_err("ingest_tokens = [\"a\"]"),
            "`ingest_tokens` moved: set `ingest.tokens` in the [ingest] section"
        );
    }

    #[test]
    fn legacy_read_timeout_names_its_new_place() {
        assert_eq!(
            parse_err("read_timeout_secs = 5"),
            "`read_timeout_secs` moved: set `ingest.read_timeout_secs` in the [ingest] section"
        );
    }

    #[test]
    fn legacy_data_dir_names_its_new_place() {
        assert_eq!(
            parse_err("data_dir = \"/d\""),
            "`data_dir` moved: set `storage.data_dir` in the [storage] section"
        );
    }

    #[test]
    fn old_integration_config_names_the_ingest_section() {
        let text = "listen = \"127.0.0.1:0\"\ndata_dir = \"/tmp/data\"\ningest_tokens = [\"secret\", \"other\"]\nread_timeout_secs = 60\n";
        let message = parse_err(text);
        assert!(message.contains("[ingest]"));
        assert_eq!(
            message,
            "`listen` moved: set `ingest.listen` in the [ingest] section"
        );
    }
}
