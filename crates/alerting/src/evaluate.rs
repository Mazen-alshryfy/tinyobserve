use std::future::Future;

use tinyobserve_telemetry::QueryError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Ok,
    Firing,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Ok => "ok",
            State::Firing => "firing",
        }
    }

    pub fn parse(text: &str) -> Option<State> {
        match text {
            "ok" => Some(State::Ok),
            "firing" => Some(State::Firing),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub monitor: String,
    pub group: String,
    pub state: State,
    pub since_unix_nano: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub monitor: String,
    pub group: String,
    pub from: Option<State>,
    pub to: State,
    pub at_unix_nano: u64,
    pub connectors: Vec<String>,
    pub labels: String,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("query failed: {0}")]
    Query(#[from] QueryError),
    #[error("alert store failed: {0}")]
    Store(String),
    #[error("notification failed: {0}")]
    Send(String),
}

pub trait AlertStore: Send + Sync {
    fn alerts(&self) -> impl Future<Output = Result<Vec<Alert>, Error>> + Send;

    /// Each change applies only if the stored state still equals `from`.
    fn record(&self, changes: Vec<Change>) -> impl Future<Output = Result<(), Error>> + Send;

    /// Drops the Alerts of a Monitor and keeps its changes.
    fn forget(&self, monitor: String) -> impl Future<Output = Result<(), Error>> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_round_trips_through_its_text() {
        for state in [State::Ok, State::Firing] {
            assert_eq!(State::parse(state.as_str()), Some(state));
        }
        assert_eq!(State::parse("resolved"), None);
    }
}
