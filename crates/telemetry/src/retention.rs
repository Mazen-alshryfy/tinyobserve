use serde::Deserialize;

use crate::Signal;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub logs_retention_days: u32,
    pub metrics_retention_days: u32,
    pub traces_retention_days: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            logs_retention_days: 7,
            metrics_retention_days: 30,
            traces_retention_days: 7,
        }
    }
}

impl Config {
    pub fn retention_days(&self, signal: Signal) -> u32 {
        match signal {
            Signal::Logs => self.logs_retention_days,
            Signal::Metrics => self.metrics_retention_days,
            Signal::Traces => self.traces_retention_days,
        }
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        for signal in Signal::ALL {
            if self.retention_days(signal) == 0 {
                return Err(ConfigError::ZeroRetention(signal.as_str()));
            }
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("telemetry.{0}_retention_days must be at least 1")]
    ZeroRetention(&'static str),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults() {
        let config = Config::default();
        assert_eq!(config.logs_retention_days, 7);
        assert_eq!(config.metrics_retention_days, 30);
        assert_eq!(config.traces_retention_days, 7);
        config.validate().unwrap();
    }

    #[test]
    fn days_per_signal() {
        let config = Config::default();
        assert_eq!(config.retention_days(Signal::Logs), 7);
        assert_eq!(config.retention_days(Signal::Metrics), 30);
        assert_eq!(config.retention_days(Signal::Traces), 7);
    }

    #[test]
    fn zero_is_refused_per_signal() {
        for signal in Signal::ALL {
            let mut config = Config::default();
            match signal {
                Signal::Logs => config.logs_retention_days = 0,
                Signal::Metrics => config.metrics_retention_days = 0,
                Signal::Traces => config.traces_retention_days = 0,
            }
            let message = config.validate().unwrap_err().to_string();
            assert!(message.contains(&format!("telemetry.{}_retention_days", signal.as_str())));
        }
    }
}
