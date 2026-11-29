use std::fs;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use subtle::{Choice, ConstantTimeEq};

pub type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    pub data_dir: PathBuf,
    pub ingest_tokens: Vec<String>,
    #[serde(default = "default_read_timeout_secs")]
    pub read_timeout_secs: u64,
}

fn default_listen() -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, 4318))
}

fn default_read_timeout_secs() -> u64 {
    10
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, Error> {
        let text = fs::read_to_string(path)
            .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self, Error> {
        let config: Config = toml::from_str(text)?;
        if config.ingest_tokens.is_empty() {
            return Err("ingest_tokens must list at least one token".into());
        }
        if config.ingest_tokens.iter().any(String::is_empty) {
            return Err("ingest_tokens must not contain an empty token".into());
        }
        if config.read_timeout_secs == 0 {
            return Err("read_timeout_secs must be at least 1".into());
        }
        Ok(config)
    }

    /// Checks an `Authorization` header value against every token without an early exit.
    pub fn accepts(&self, authorization: Option<&[u8]>) -> bool {
        let Some(header) = authorization else {
            return false;
        };
        const PREFIX: &[u8] = b"bearer ";
        if header.len() < PREFIX.len() || !header[..PREFIX.len()].eq_ignore_ascii_case(PREFIX) {
            return false;
        }
        let presented = &header[PREFIX.len()..];
        self.ingest_tokens
            .iter()
            .fold(Choice::from(0), |found, token| {
                found | token.as_bytes().ct_eq(presented)
            })
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(tokens: &str) -> Config {
        Config::parse(&format!("data_dir = \"/data\"\ningest_tokens = {tokens}")).unwrap()
    }

    #[test]
    fn defaults_apply() {
        let config = config("[\"a\"]");
        assert_eq!(config.listen, "127.0.0.1:4318".parse().unwrap());
        assert_eq!(config.data_dir, PathBuf::from("/data"));
        assert_eq!(config.read_timeout_secs, 10);
    }

    #[test]
    fn zero_read_timeout_is_refused() {
        let text = "data_dir = \"/d\"\ningest_tokens = [\"a\"]\nread_timeout_secs = 0";
        let err = Config::parse(text).unwrap_err();
        assert!(err.to_string().contains("at least 1"));
    }

    #[test]
    fn unknown_key_is_refused() {
        let text = "data_dir = \"/d\"\ningest_tokens = [\"a\"]\nextra = 1";
        assert!(Config::parse(text).is_err());
    }

    #[test]
    fn empty_token_list_is_refused() {
        let err = Config::parse("data_dir = \"/d\"\ningest_tokens = []").unwrap_err();
        assert!(err.to_string().contains("at least one token"));
    }

    #[test]
    fn empty_token_is_refused() {
        let err = Config::parse("data_dir = \"/d\"\ningest_tokens = [\"a\", \"\"]").unwrap_err();
        assert!(err.to_string().contains("empty token"));
    }

    #[test]
    fn accepts_every_configured_token() {
        let config = config("[\"first\", \"second\"]");
        assert!(config.accepts(Some(b"Bearer first")));
        assert!(config.accepts(Some(b"bEaReR second")));
    }

    #[test]
    fn refuses_everything_else() {
        let config = config("[\"secret\"]");
        assert!(!config.accepts(Some(b"Bearer wrong")));
        assert!(!config.accepts(None));
        assert!(!config.accepts(Some(b"Basic secret")));
        assert!(!config.accepts(Some(b"Bearer secre")));
        assert!(!config.accepts(Some(b"secret")));
    }
}
