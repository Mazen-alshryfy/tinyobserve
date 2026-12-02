use serde::Deserialize;

use crate::{Error, PartitionStore, Signal};

const NANOS_PER_DAY: u64 = 86_400_000_000_000;

/// Retention and disk cap settings of the `telemetry` config section.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Days of logs kept, at least 1.
    pub logs_retention_days: u32,
    /// Days of metrics kept, at least 1.
    pub metrics_retention_days: u32,
    /// Days of traces kept, at least 1.
    pub traces_retention_days: u32,
    /// Disk usage percent above which the oldest days are dropped, from 1 to 99.
    pub disk_cap_percent: u8,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            logs_retention_days: 7,
            metrics_retention_days: 30,
            traces_retention_days: 7,
            disk_cap_percent: 80,
        }
    }
}

impl Config {
    /// Days kept for `signal`.
    #[must_use]
    pub fn retention_days(&self, signal: Signal) -> u32 {
        match signal {
            Signal::Logs => self.logs_retention_days,
            Signal::Metrics => self.metrics_retention_days,
            Signal::Traces => self.traces_retention_days,
        }
    }

    /// Oldest unix nanosecond kept for `signal` at `now_unix_nano`.
    pub(crate) fn cutoff(&self, signal: Signal, now_unix_nano: u64) -> u64 {
        let days = u64::from(self.retention_days(signal).max(1));
        now_unix_nano.saturating_sub(days.saturating_mul(NANOS_PER_DAY))
    }

    /// Errors on a zero retention or a disk cap outside 1 to 99.
    pub fn validate(&self) -> Result<(), ConfigError> {
        for signal in Signal::ALL {
            if self.retention_days(signal) == 0 {
                return Err(ConfigError::ZeroRetention(signal.as_str()));
            }
        }
        if !(1..=99).contains(&self.disk_cap_percent) {
            return Err(ConfigError::DiskCapOutOfRange);
        }
        Ok(())
    }
}

/// A setting that is out of range.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// A retention of 0 days; carries the signal name.
    #[error("telemetry.{0}_retention_days must be at least 1")]
    ZeroRetention(&'static str),
    /// The disk cap is not between 1 and 99 percent.
    #[error("telemetry.disk_cap_percent must be between 1 and 99")]
    DiskCapOutOfRange,
}

/// Drops each signal's partitions older than its retention period.
pub struct Retention<S> {
    store: S,
    config: Config,
}

impl<S: PartitionStore> Retention<S> {
    /// Applies `config` to `store`.
    pub fn new(store: S, config: Config) -> Self {
        Self { store, config }
    }

    /// Tries every signal even after a failure and returns the first error.
    pub async fn run(&self, now_unix_nano: u64) -> Result<(), Error> {
        let mut first = None;
        for signal in Signal::ALL {
            let cutoff = self.config.cutoff(signal, now_unix_nano);
            if let Err(err) = self
                .store
                .drop_partitions_before(signal, cutoff, now_unix_nano)
                .await
            {
                first.get_or_insert(err);
            }
        }
        first.map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::task::{Context, Poll, Waker};

    use super::*;

    const DAY: u64 = NANOS_PER_DAY;

    type Calls = Vec<(Signal, u64, u64)>;

    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<(Signal, u64, u64)>>,
        fail: Option<Signal>,
    }

    impl PartitionStore for Fake {
        fn drop_partitions_before(
            &self,
            signal: Signal,
            cutoff_unix_nano: u64,
            now_unix_nano: u64,
        ) -> impl Future<Output = Result<(), Error>> + Send {
            self.calls
                .lock()
                .unwrap()
                .push((signal, cutoff_unix_nano, now_unix_nano));
            std::future::ready(if self.fail == Some(signal) {
                Err(Error::StorageUnavailable)
            } else {
                Ok(())
            })
        }

        fn drop_oldest_day(
            &self,
            _now_unix_nano: u64,
        ) -> impl Future<Output = Result<bool, Error>> + Send {
            std::future::ready(Ok(false))
        }
    }

    fn run(config: Config, fail: Option<Signal>, now: u64) -> (Result<(), Error>, Calls) {
        let retention = Retention::new(
            Fake {
                fail,
                ..Fake::default()
            },
            config,
        );
        let result = {
            let mut future = std::pin::pin!(retention.run(now));
            let Poll::Ready(result) = future
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
            else {
                panic!("retention did not finish in one poll");
            };
            result
        };
        (result, retention.store.calls.into_inner().unwrap())
    }

    #[test]
    fn cutoffs_follow_each_signal_days() {
        let now = 40 * DAY + 5;
        let (result, calls) = run(Config::default(), None, now);
        result.unwrap();
        assert_eq!(
            calls,
            vec![
                (Signal::Logs, 33 * DAY + 5, now),
                (Signal::Metrics, 10 * DAY + 5, now),
                (Signal::Traces, 33 * DAY + 5, now),
            ]
        );
    }

    #[test]
    fn huge_retention_saturates_to_zero() {
        let config = Config {
            logs_retention_days: u32::MAX,
            ..Config::default()
        };
        let (_, calls) = run(config, None, 40 * DAY);
        assert_eq!(calls[0].1, 0);
    }

    #[test]
    fn zero_days_behaves_like_one() {
        let config = Config {
            logs_retention_days: 0,
            ..Config::default()
        };
        let (_, calls) = run(config, None, 40 * DAY);
        assert_eq!(calls[0].1, 39 * DAY);
    }

    #[test]
    fn failure_does_not_stop_other_signals() {
        let (result, calls) = run(Config::default(), Some(Signal::Logs), 40 * DAY);
        assert!(matches!(result, Err(Error::StorageUnavailable)));
        let signals: Vec<_> = calls.iter().map(|call| call.0).collect();
        assert_eq!(signals, Signal::ALL);
    }

    #[test]
    fn defaults() {
        let config = Config::default();
        assert_eq!(config.logs_retention_days, 7);
        assert_eq!(config.metrics_retention_days, 30);
        assert_eq!(config.traces_retention_days, 7);
        assert_eq!(config.disk_cap_percent, 80);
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

    #[test]
    fn disk_cap_outside_1_to_99_is_refused() {
        for percent in [0, 100] {
            let config = Config {
                disk_cap_percent: percent,
                ..Config::default()
            };
            let message = config.validate().unwrap_err().to_string();
            assert!(message.contains("telemetry.disk_cap_percent"));
        }
    }

    #[test]
    fn disk_cap_bounds_are_accepted() {
        for percent in [1, 99] {
            let config = Config {
                disk_cap_percent: percent,
                ..Config::default()
            };
            config.validate().unwrap();
        }
    }
}
