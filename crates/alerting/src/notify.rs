use std::collections::HashSet;
use std::future::Future;
use std::time::Duration;

use crate::{Config, Connector, Error, State};

const NANOS: u64 = 1_000_000_000;

pub const MAX_AGE: u64 = 24 * 3600 * NANOS;
pub const MIN_BACKOFF: u64 = 10 * NANOS;
pub const MAX_BACKOFF: u64 = 3600 * NANOS;
pub const BATCH: usize = 100;
/// How long Alert changes and failed Notifications are kept.
pub const KEEP: Duration = Duration::from_hours(30 * 24);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    pub id: i64,
    pub connector: String,
    pub monitor: String,
    pub labels: String,
    pub to: State,
    pub created_unix_nano: u64,
    pub next_unix_nano: u64,
}

impl Notification {
    #[must_use]
    pub fn is_firing(&self) -> bool {
        // firing and no_data both page
        self.to != State::Ok
    }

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

pub trait Outbox: Send + Sync {
    /// Non-failed rows ordered by id, at most `limit` per connector so one stuck connector
    /// cannot hide the rows of another.
    fn pending(
        &self,
        limit: usize,
    ) -> impl Future<Output = Result<Vec<Notification>, Error>> + Send;

    fn delivered(&self, id: i64) -> impl Future<Output = Result<(), Error>> + Send;

    fn retry(&self, id: i64, next_unix_nano: u64)
    -> impl Future<Output = Result<(), Error>> + Send;

    fn failed(&self, id: i64, at_unix_nano: u64) -> impl Future<Output = Result<(), Error>> + Send;

    /// Drops history older than `before_unix_nano`. Pending rows are kept.
    fn prune(&self, before_unix_nano: u64) -> impl Future<Output = Result<(), Error>> + Send;
}

pub trait Notifier: Send + Sync {
    fn send(
        &self,
        connector: &Connector,
        notification: &Notification,
    ) -> impl Future<Output = Result<(), Error>> + Send;
}

#[derive(Debug)]
pub enum Dispatched {
    Delivered(Notification),
    Retrying(Notification, Error),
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
        let sent = match config.connectors.iter().find(|c| c.name == row.connector) {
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
        Connector {
            name: name.into(),
            server: "https://ntfy.example".into(),
            topic: "t".into(),
            token_env: None,
        }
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
    fn a_clock_that_went_back_does_not_panic() {
        let mock = Mock::default();
        *mock.failing.lock().unwrap() = true;
        mock.rows.lock().unwrap().push(row(1, "a", 100 * S, 0));
        run(&mock, 50 * S);
        assert_eq!(next_of(&mock, 1), 60 * S);
    }
}
