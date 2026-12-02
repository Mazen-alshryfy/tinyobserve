use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::time::Duration;

use crate::evaluator::{label_text, labels_of};
use crate::{Config, Connector, Error, State};

const NANOS: u64 = 1_000_000_000;

/// Age in nanoseconds after which a failing notification is given up.
pub const MAX_AGE: u64 = 24 * 3600 * NANOS;
/// Shortest wait before a retry, in nanoseconds.
pub const MIN_BACKOFF: u64 = 10 * NANOS;
/// Longest wait before a retry, in nanoseconds.
pub const MAX_BACKOFF: u64 = 3600 * NANOS;
/// Most pending rows read per connector in one dispatch.
pub const BATCH: usize = 100;
/// How long Alert changes and failed Notifications are kept.
pub const KEEP: Duration = Duration::from_hours(30 * 24);

/// A queued message about one alert state change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    /// Id of the outbox row.
    pub id: i64,
    /// Name of the target connector.
    pub connector: String,
    /// Name of the monitor.
    pub monitor: String,
    /// Human-readable `by` labels of the group.
    pub labels: String,
    /// Canonical key of the group, the same as `Alert::group`.
    pub group: String,
    /// State the alert changed from.
    pub from: State,
    /// State the alert changed to.
    pub to: State,
    /// When the change happened, in Unix nanoseconds.
    pub created_unix_nano: u64,
    /// Earliest time of the next send attempt, in Unix nanoseconds.
    pub next_unix_nano: u64,
}

impl Notification {
    /// The `by` labels of the group, with `None` for a label the series lacks. A key that
    /// cannot be decoded gives an empty map.
    #[must_use]
    pub fn group_labels(&self) -> BTreeMap<String, Option<String>> {
        labels_of(&self.group)
            .into_iter()
            .map(|(name, value)| (name, value.as_ref().map(label_text)))
            .collect()
    }

    /// Whether the notification should page: anything but a recovery.
    #[must_use]
    pub fn is_firing(&self) -> bool {
        // firing and no_data both page
        self.to != State::Ok
    }

    /// Short summary of the monitor, the state and the labels, with control characters stripped.
    #[must_use]
    pub fn title(&self) -> String {
        let what = match self.to {
            State::Firing => "firing",
            State::NoData => "no data",
            State::Ok => "recovered",
        };
        let title = if self.labels.is_empty() {
            format!("{} {what}", self.monitor)
        } else {
            format!("{} {what}: {}", self.monitor, self.labels)
        };
        title.chars().filter(|c| !c.is_control()).collect()
    }
}

/// Durable queue of notifications awaiting delivery.
pub trait Outbox: Send + Sync {
    /// Non-failed rows ordered by id, at most `limit` per connector so one stuck connector
    /// cannot hide the rows of another.
    fn pending(
        &self,
        limit: usize,
    ) -> impl Future<Output = Result<Vec<Notification>, Error>> + Send;

    /// Marks the row as sent.
    fn delivered(&self, id: i64) -> impl Future<Output = Result<(), Error>> + Send;

    /// Schedules the next attempt at `next_unix_nano`.
    fn retry(&self, id: i64, next_unix_nano: u64)
    -> impl Future<Output = Result<(), Error>> + Send;

    /// Marks the row as permanently failed, so it is no longer pending.
    fn failed(&self, id: i64, at_unix_nano: u64) -> impl Future<Output = Result<(), Error>> + Send;

    /// Drops history older than `before_unix_nano`. Pending rows are kept.
    fn prune(&self, before_unix_nano: u64) -> impl Future<Output = Result<(), Error>> + Send;
}

/// Delivers a notification to a connector.
pub trait Notifier: Send + Sync {
    /// Sends `notification` to `connector`. `dispatch` retries failures with backoff.
    fn send(
        &self,
        connector: &Connector,
        notification: &Notification,
    ) -> impl Future<Output = Result<(), Error>> + Send;
}

/// Outcome of dispatching one row.
#[derive(Debug)]
pub enum Dispatched {
    /// Sent and marked as delivered.
    Delivered(Notification),
    /// The send failed and the row was rescheduled with a backoff.
    Retrying(Notification, Error),
    /// The send failed and the row is older than `MAX_AGE`, so it was given up.
    Failed(Notification, Error),
}

/// Sends pending rows in order. A connector with a row that is not due or just failed to
/// send is skipped for the rest of the tick, so its notifications stay in order.
pub async fn dispatch(
    outbox: &impl Outbox,
    notifier: &impl Notifier,
    config: &Config,
    now_unix_nano: u64,
) -> Result<Vec<Dispatched>, Error> {
    let mut blocked: HashSet<String> = HashSet::new();
    let mut done = Vec::new();
    for row in outbox.pending(BATCH).await? {
        if blocked.contains(&row.connector) {
            continue;
        }
        if row.next_unix_nano > now_unix_nano {
            blocked.insert(row.connector.clone());
            continue;
        }
        let sent = match config.connectors.iter().find(|c| c.name() == row.connector) {
            Some(connector) => notifier.send(connector, &row).await,
            None => Err(Error::Send(
                format!("unknown connector {}", row.connector).into(),
            )),
        };
        match sent {
            Ok(()) => {
                outbox.delivered(row.id).await?;
                done.push(Dispatched::Delivered(row));
            }
            Err(error) => {
                let age = now_unix_nano.saturating_sub(row.created_unix_nano);
                if age >= MAX_AGE {
                    outbox.failed(row.id, now_unix_nano).await?;
                    done.push(Dispatched::Failed(row, error));
                } else {
                    let wait = age.clamp(MIN_BACKOFF, MAX_BACKOFF);
                    outbox
                        .retry(row.id, now_unix_nano.saturating_add(wait))
                        .await?;
                    blocked.insert(row.connector.clone());
                    done.push(Dispatched::Retrying(row, error));
                }
            }
        }
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll, Waker};

    use super::*;

    const S: u64 = NANOS;

    fn poll_ready<T>(future: impl Future<Output = T>) -> T {
        let mut future = std::pin::pin!(future);
        let Poll::Ready(result) = future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        else {
            panic!("future did not finish in one poll");
        };
        result
    }

    #[derive(Clone, Default)]
    struct Mock {
        rows: Arc<Mutex<Vec<Notification>>>,
        sent: Arc<Mutex<Vec<i64>>>,
        failing: Arc<Mutex<bool>>,
        failed: Arc<Mutex<Vec<(i64, u64)>>>,
    }

    impl Outbox for Mock {
        async fn pending(&self, limit: usize) -> Result<Vec<Notification>, Error> {
            Ok(self
                .rows
                .lock()
                .unwrap()
                .iter()
                .take(limit)
                .cloned()
                .collect())
        }

        async fn delivered(&self, id: i64) -> Result<(), Error> {
            self.rows.lock().unwrap().retain(|r| r.id != id);
            Ok(())
        }

        async fn retry(&self, id: i64, next: u64) -> Result<(), Error> {
            for row in self.rows.lock().unwrap().iter_mut().filter(|r| r.id == id) {
                row.next_unix_nano = next;
            }
            Ok(())
        }

        async fn prune(&self, _: u64) -> Result<(), Error> {
            Ok(())
        }

        async fn failed(&self, id: i64, at: u64) -> Result<(), Error> {
            self.rows.lock().unwrap().retain(|r| r.id != id);
            self.failed.lock().unwrap().push((id, at));
            Ok(())
        }
    }

    impl Notifier for Mock {
        async fn send(&self, _: &Connector, n: &Notification) -> Result<(), Error> {
            self.sent.lock().unwrap().push(n.id);
            if *self.failing.lock().unwrap() {
                Err(Error::Send("down".into()))
            } else {
                Ok(())
            }
        }
    }

    fn connector(name: &str) -> Connector {
        Connector::Ntfy(crate::NtfyConnector {
            name: name.into(),
            server: "https://ntfy.example".into(),
            topic: "t".into(),
            token_env: None,
        })
    }

    fn config() -> Config {
        Config {
            monitors: Vec::new(),
            connectors: vec![connector("a"), connector("b")],
        }
    }

    fn row(id: i64, connector: &str, created: u64, next: u64) -> Notification {
        Notification {
            id,
            connector: connector.into(),
            monitor: "hot".into(),
            labels: "host=a".into(),
            group: r#"{"host":{"s":"a"}}"#.into(),
            from: State::Ok,
            to: State::Firing,
            created_unix_nano: created,
            next_unix_nano: next,
        }
    }

    fn run(mock: &Mock, now: u64) -> Vec<Dispatched> {
        poll_ready(dispatch(mock, mock, &config(), now)).unwrap()
    }

    fn next_of(mock: &Mock, id: i64) -> u64 {
        let rows = mock.rows.lock().unwrap();
        rows.iter().find(|r| r.id == id).unwrap().next_unix_nano
    }

    #[test]
    fn a_due_row_is_delivered() {
        let mock = Mock::default();
        mock.rows.lock().unwrap().push(row(1, "a", 0, 0));
        let out = run(&mock, 5 * S);
        assert!(matches!(out.as_slice(), [Dispatched::Delivered(n)] if n.id == 1));
        assert!(mock.rows.lock().unwrap().is_empty());
    }

    #[test]
    fn retry_waits_as_long_as_the_age_within_bounds() {
        for (age, wait) in [(0, 10 * S), (2400 * S, 2400 * S), (3 * 3600 * S, 3600 * S)] {
            let mock = Mock::default();
            *mock.failing.lock().unwrap() = true;
            let created = 1000 * S;
            mock.rows.lock().unwrap().push(row(1, "a", created, 0));
            let now = created + age;
            let out = run(&mock, now);
            assert!(matches!(out.as_slice(), [Dispatched::Retrying(..)]));
            assert_eq!(next_of(&mock, 1), now + wait);
        }
    }

    #[test]
    fn a_row_fails_for_good_at_exactly_the_max_age() {
        let mock = Mock::default();
        *mock.failing.lock().unwrap() = true;
        mock.rows.lock().unwrap().push(row(1, "a", 0, 0));
        let out = run(&mock, MAX_AGE);
        assert!(matches!(out.as_slice(), [Dispatched::Failed(..)]));
        assert_eq!(*mock.failed.lock().unwrap(), [(1, MAX_AGE)]);
        run(&mock, MAX_AGE + S);
        assert_eq!(*mock.sent.lock().unwrap(), [1]);
    }

    #[test]
    fn a_row_not_due_blocks_later_rows_of_its_connector_only() {
        let mock = Mock::default();
        {
            let mut rows = mock.rows.lock().unwrap();
            rows.push(row(1, "a", 0, 100 * S));
            rows.push(row(2, "a", 0, 0));
            rows.push(row(3, "b", 0, 0));
        }
        run(&mock, 10 * S);
        assert_eq!(*mock.sent.lock().unwrap(), [3]);
    }

    #[test]
    fn a_failed_head_blocks_later_rows_this_tick() {
        let mock = Mock::default();
        *mock.failing.lock().unwrap() = true;
        {
            let mut rows = mock.rows.lock().unwrap();
            rows.push(row(1, "a", 0, 0));
            rows.push(row(2, "a", 0, 0));
        }
        run(&mock, 5 * S);
        assert_eq!(*mock.sent.lock().unwrap(), [1]);
    }

    #[test]
    fn an_unknown_connector_is_retried_with_its_name_in_the_error() {
        let mock = Mock::default();
        mock.rows.lock().unwrap().push(row(1, "gone", 0, 0));
        let out = run(&mock, 5 * S);
        let [Dispatched::Retrying(_, error)] = out.as_slice() else {
            panic!("expected a retry");
        };
        assert!(error.to_string().contains("gone"));
        assert!(mock.sent.lock().unwrap().is_empty());
    }

    #[test]
    fn titles_name_the_state_and_drop_empty_labels() {
        let mut n = row(1, "a", 0, 0);
        assert_eq!(n.title(), "hot firing: host=a");
        n.to = State::NoData;
        assert_eq!(n.title(), "hot no data: host=a");
        assert!(n.is_firing());
        n.to = State::Ok;
        assert!(!n.is_firing());
        assert_eq!(n.title(), "hot recovered: host=a");
        n.labels = String::new();
        assert_eq!(n.title(), "hot recovered");
        n.monitor = "ho\nt".into();
        assert_eq!(n.title(), "hot recovered");
    }

    #[test]
    fn group_labels_decode_the_group_key() {
        let mut n = row(1, "a", 0, 0);
        let map = |pairs: &[(&str, Option<&str>)]| -> BTreeMap<String, Option<String>> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_string(), v.map(str::to_string)))
                .collect()
        };
        assert_eq!(n.group_labels(), map(&[("host", Some("a"))]));
        n.group = r#"{"port":{"i":80}}"#.into();
        assert_eq!(n.group_labels(), map(&[("port", Some("80"))]));
        n.group = r#"{"zone":null}"#.into();
        assert_eq!(n.group_labels(), map(&[("zone", None)]));
        n.group = "{}".into();
        assert!(n.group_labels().is_empty());
        n.group = "not json".into();
        assert!(n.group_labels().is_empty());
    }

    #[test]
    fn label_text_pins_every_value_kind() {
        use tinyobserve_telemetry::{AnyValue, KeyValue};
        assert_eq!(label_text(&AnyValue::Bool(true)), "true");
        assert_eq!(label_text(&AnyValue::Double(1.5)), "1.5");
        assert_eq!(label_text(&AnyValue::Bytes(vec![1, 2])), "Bytes([1, 2])");
        assert_eq!(
            label_text(&AnyValue::Array(vec![AnyValue::Int(1)])),
            "Array([Int(1)])"
        );
        let kv = KeyValue {
            key: "k".into(),
            value: None,
        };
        assert_eq!(
            label_text(&AnyValue::KeyValueList(vec![kv])),
            r#"KeyValueList([KeyValue { key: "k", value: None }])"#
        );
        assert_eq!(label_text(&AnyValue::Empty), "Empty");
    }

    #[test]
    fn a_clock_that_went_back_does_not_panic() {
        let mock = Mock::default();
        *mock.failing.lock().unwrap() = true;
        mock.rows.lock().unwrap().push(row(1, "a", 100 * S, 0));
        run(&mock, 50 * S);
        assert_eq!(next_of(&mock, 1), 60 * S);
    }
}
