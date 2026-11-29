use std::net::{Ipv4Addr, SocketAddr};

use serde::Deserialize;
use subtle::{Choice, ConstantTimeEq};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    pub tokens: Vec<String>,
    #[serde(default = "default_timeout_secs")]
    pub read_timeout_secs: u64,
    #[serde(default = "default_timeout_secs")]
    pub search_timeout_secs: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("api.tokens must list at least one token")]
    NoTokens,
    #[error("api.tokens must not contain an empty token")]
    EmptyToken,
    #[error("api.read_timeout_secs must be at least 1")]
    ZeroReadTimeout,
    #[error("api.search_timeout_secs must be at least 1")]
    ZeroSearchTimeout,
}

fn default_listen() -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, 8080))
}

fn default_timeout_secs() -> u64 {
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
        if self.search_timeout_secs == 0 {
            return Err(ConfigError::ZeroSearchTimeout);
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
        self.accepts_token(&header[PREFIX.len()..])
    }

    /// Checks a presented token against every configured token without an early exit.
    pub(crate) fn accepts_token(&self, presented: &[u8]) -> bool {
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
            read_timeout_secs: default_timeout_secs(),
            search_timeout_secs: default_timeout_secs(),
        }
    }

    #[test]
    fn validate_matrix() {
        assert!(config(&["a", "b"]).validate().is_ok());
        let err = config(&[]).validate().unwrap_err();
        assert!(err.to_string().contains("api.tokens"));
        let err = config(&["a", ""]).validate().unwrap_err();
        assert!(matches!(err, ConfigError::EmptyToken));
        let err = Config {
            read_timeout_secs: 0,
            ..config(&["a"])
        }
        .validate()
        .unwrap_err();
        assert!(err.to_string().contains("api.read_timeout_secs"));
        let err = Config {
            search_timeout_secs: 0,
            ..config(&["a"])
        }
        .validate()
        .unwrap_err();
        assert!(err.to_string().contains("api.search_timeout_secs"));
    }

    #[test]
    fn accepts_every_configured_token() {
        let config = config(&["first", "second"]);
        assert!(config.accepts(Some(b"Bearer first")));
        assert!(config.accepts(Some(b"bEaReR second")));
    }

    #[test]
    fn accepts_token_matches_exactly() {
        let config = config(&["first", "second"]);
        assert!(config.accepts_token(b"second"));
        assert!(!config.accepts_token(b"secon"));
        assert!(!config.accepts_token(b""));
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
