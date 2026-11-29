use std::net::{Ipv4Addr, SocketAddr};

use serde::Deserialize;
use subtle::{Choice, ConstantTimeEq};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    pub tokens: Vec<String>,
    #[serde(default = "default_read_timeout_secs")]
    pub read_timeout_secs: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("ingest.tokens must list at least one token")]
    NoTokens,
    #[error("ingest.tokens must not contain an empty token")]
    EmptyToken,
    #[error("ingest.read_timeout_secs must be at least 1")]
    ZeroReadTimeout,
}

fn default_listen() -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, 4318))
}

fn default_read_timeout_secs() -> u64 {
    10
}

impl Config {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.tokens.is_empty() {
            return Err(ConfigError::NoTokens);
        }
        if self.tokens.iter().any(String::is_empty) {
            return Err(ConfigError::EmptyToken);
        }
        if self.read_timeout_secs == 0 {
            return Err(ConfigError::ZeroReadTimeout);
        }
        Ok(())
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
        self.tokens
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

    fn config(tokens: &[&str]) -> Config {
        Config {
            listen: default_listen(),
            tokens: tokens.iter().map(|token| (*token).to_owned()).collect(),
            read_timeout_secs: default_read_timeout_secs(),
        }
    }

    #[test]
    fn accepts_every_configured_token() {
        let config = config(&["first", "second"]);
        assert!(config.accepts(Some(b"Bearer first")));
        assert!(config.accepts(Some(b"bEaReR second")));
    }

    #[test]
    fn refuses_everything_else() {
        let config = config(&["secret"]);
        assert!(!config.accepts(Some(b"Bearer wrong")));
        assert!(!config.accepts(None));
        assert!(!config.accepts(Some(b"Basic secret")));
        assert!(!config.accepts(Some(b"Bearer secre")));
        assert!(!config.accepts(Some(b"secret")));
    }
}
