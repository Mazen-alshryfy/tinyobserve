use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use rusqlite::{Connection, params};
use tinyobserve_alerting::{Alert, AlertStore, Change, Error, Notification, Outbox, State};
use tinyobserve_telemetry::{nanos_from_sql, nanos_to_sql};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS alerts (
    monitor TEXT NOT NULL,
    group_labels TEXT NOT NULL,
    state TEXT NOT NULL,
    since INTEGER NOT NULL,
    PRIMARY KEY (monitor, group_labels)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS changes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    monitor TEXT NOT NULL,
    group_labels TEXT NOT NULL,
    from_state TEXT NOT NULL,
    to_state TEXT NOT NULL,
    time INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS notifications (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    connector TEXT NOT NULL,
    monitor TEXT NOT NULL,
    group_labels TEXT NOT NULL,
    labels TEXT NOT NULL,
    from_state TEXT NOT NULL DEFAULT 'ok',
    to_state TEXT NOT NULL,
    created INTEGER NOT NULL,
    next_at INTEGER NOT NULL,
    failed INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS notifications_failed_id ON notifications (failed, id);
";

#[derive(Clone)]
pub struct SqliteAlertStore(Arc<Mutex<Connection>>);

fn store(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Error {
    Error::Store(error.into())
}

/// Adds `notifications.from_state` to older files, copied from the matching change.
fn migrate(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.transaction()?;
    if tx
        .prepare("SELECT from_state FROM notifications LIMIT 0")
        .is_err()
    {
        tx.execute_batch(
            "ALTER TABLE notifications ADD COLUMN from_state TEXT NOT NULL DEFAULT 'ok'; \
             UPDATE notifications SET from_state = COALESCE(( \
                 SELECT c.from_state FROM changes c \
                 WHERE c.monitor = notifications.monitor \
                 AND c.group_labels = notifications.group_labels \
                 AND c.time = notifications.created \
                 ORDER BY c.id DESC LIMIT 1), 'ok');",
        )?;
    }
    tx.pragma_update(None, "user_version", 3)?;
    tx.commit()
}

impl SqliteAlertStore {
    pub fn open(path: &Path) -> Result<Self, rusqlite::Error> {
        let mut conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.execute_batch(SCHEMA)?;
        migrate(&mut conn)?;
        Ok(Self(Arc::new(Mutex::new(conn))))
    }

    async fn run<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut Connection) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let conn = Arc::clone(&self.0);
        tokio::task::spawn_blocking(move || {
            job(&mut conn.lock().unwrap_or_else(PoisonError::into_inner))
        })
        .await
        .map_err(store)?
    }
}

type Row = (String, String, String, i64, bool);

impl AlertStore for SqliteAlertStore {
    async fn alerts(&self) -> Result<Vec<Alert>, Error> {
        self.run(|conn| {
            let mut statement = conn
                .prepare(
                    "SELECT monitor, group_labels, state, since, EXISTS ( \
                         SELECT 1 FROM notifications n \
                         WHERE n.monitor = a.monitor AND n.group_labels = a.group_labels \
                         AND n.created = a.since AND n.failed = 1) \
                     FROM alerts a",
                )
                .map_err(store)?;
            let rows = statement
                .query_map([], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })
                .map_err(store)?;
            let mut alerts = Vec::new();
            for row in rows {
                let (monitor, group, state, since, failed): Row = row.map_err(store)?;
                let state = State::parse(&state)
                    .ok_or_else(|| Error::Store(format!("unknown alert state {state:?}").into()))?;
                alerts.push(Alert {
                    monitor,
                    group,
                    state,
                    since_unix_nano: nanos_from_sql(since).map_err(store)?,
                    notification_failed: failed,
                });
            }
            Ok(alerts)
        })
        .await
    }

    async fn record(&self, changes: Vec<Change>) -> Result<(), Error> {
        self.run(move |conn| {
            let tx = conn.transaction().map_err(store)?;
            for c in &changes {
                let at = nanos_to_sql(c.at_unix_nano).map_err(store)?;
                let rows = match c.from {
                    None => tx.execute(
                        "INSERT INTO alerts (monitor, group_labels, state, since) \
                         VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
                        params![c.monitor, c.group, c.to.as_str(), at],
                    ),
                    Some(from) => tx.execute(
                        "UPDATE alerts SET state = ?3, since = ?4 \
                         WHERE monitor = ?1 AND group_labels = ?2 AND state = ?5",
                        params![c.monitor, c.group, c.to.as_str(), at, from.as_str()],
                    ),
                }
                .map_err(store)?;
                // A new Alert that starts ok is not a change.
                if rows == 1 && (c.from.is_some() || c.to != State::Ok) {
                    tx.execute(
                        "INSERT INTO changes (monitor, group_labels, from_state, to_state, time) \
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![
                            c.monitor,
                            c.group,
                            c.from.unwrap_or(State::Ok).as_str(),
                            c.to.as_str(),
                            at
                        ],
                    )
                    .map_err(store)?;
                    for connector in &c.connectors {
                        tx.execute(
                            "INSERT INTO notifications \
                             (connector, monitor, group_labels, labels, from_state, to_state, \
                              created, next_at) \
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                            params![
                                connector,
                                c.monitor,
                                c.group,
                                c.labels,
                                c.from.unwrap_or(State::Ok).as_str(),
                                c.to.as_str(),
                                at
                            ],
                        )
                        .map_err(store)?;
                    }
                }
            }
            tx.commit().map_err(store)
        })
        .await
    }

    async fn forget(&self, monitor: String) -> Result<(), Error> {
        self.run(move |conn| {
            conn.execute("DELETE FROM alerts WHERE monitor = ?1", [monitor])
                .map(drop)
                .map_err(store)
        })
        .await
    }

    async fn forget_alerts(&self, monitor: String, groups: Vec<String>) -> Result<(), Error> {
        self.run(move |conn| {
            let tx = conn.transaction().map_err(store)?;
            for group in &groups {
                tx.execute(
                    "DELETE FROM alerts \
                     WHERE monitor = ?1 AND group_labels = ?2 AND state = 'no_data'",
                    params![monitor, group],
                )
                .map_err(store)?;
            }
            tx.commit().map_err(store)
        })
        .await
    }
}

impl Outbox for SqliteAlertStore {
    async fn pending(&self, limit: usize) -> Result<Vec<Notification>, Error> {
        self.run(move |conn| {
            let mut statement = conn
                .prepare(
                    "SELECT id, connector, monitor, group_labels, labels, from_state, to_state, created, \
                            next_at FROM ( \
                         SELECT *, ROW_NUMBER() OVER (PARTITION BY connector ORDER BY id) AS rn \
                         FROM notifications WHERE failed = 0) \
                     WHERE rn <= ?1 ORDER BY id",
                )
                .map_err(store)?;
            let rows = statement
                .query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, i64>(7)?,
                        r.get::<_, i64>(8)?,
                    ))
                })
                .map_err(store)?;
            let mut pending = Vec::new();
            for row in rows {
                let (id, connector, monitor, group, labels, from, to, created, next) =
                    row.map_err(store)?;
                let parse = |state: &str| {
                    State::parse(state).ok_or_else(|| {
                        Error::Store(format!("unknown notification state {state:?}").into())
                    })
                };
                let (from, to) = (parse(&from)?, parse(&to)?);
                pending.push(Notification {
                    id,
                    connector,
                    monitor,
                    labels,
                    group,
                    from,
                    to,
                    created_unix_nano: nanos_from_sql(created).map_err(store)?,
                    next_unix_nano: nanos_from_sql(next).map_err(store)?,
                });
            }
            Ok(pending)
        })
        .await
    }

    async fn delivered(&self, id: i64) -> Result<(), Error> {
        self.run(move |conn| {
            conn.execute("DELETE FROM notifications WHERE id = ?1", [id])
                .map(drop)
                .map_err(store)
        })
        .await
    }

    async fn retry(&self, id: i64, next_unix_nano: u64) -> Result<(), Error> {
        self.run(move |conn| {
            conn.execute(
                "UPDATE notifications SET next_at = ?2 WHERE id = ?1",
                params![id, nanos_to_sql(next_unix_nano).map_err(store)?],
            )
            .map(drop)
            .map_err(store)
        })
        .await
    }

    /// `next_at` doubles as the failure time, for pruning.
    async fn failed(&self, id: i64, at_unix_nano: u64) -> Result<(), Error> {
        self.run(move |conn| {
            conn.execute(
                "UPDATE notifications SET failed = 1, next_at = ?2 WHERE id = ?1",
                params![id, nanos_to_sql(at_unix_nano).map_err(store)?],
            )
            .map(drop)
            .map_err(store)
        })
        .await
    }

    async fn prune(&self, before_unix_nano: u64) -> Result<(), Error> {
        self.run(move |conn| {
            let before = nanos_to_sql(before_unix_nano).map_err(store)?;
            let tx = conn.transaction().map_err(store)?;
            // ponytail: unindexed scan of changes, hourly on a small table; index changes.time if it grows.
            tx.execute("DELETE FROM changes WHERE time < ?1", [before])
                .map_err(store)?;
            tx.execute(
                "DELETE FROM notifications WHERE failed = 1 AND next_at < ?1",
                [before],
            )
            .map_err(store)?;
            tx.commit().map_err(store)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    /// Database path whose per-test folder is removed on drop.
    struct TempFile(PathBuf);

    impl std::ops::Deref for TempFile {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    fn temp_file() -> TempFile {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "tinyobserve-alerting-sqlite-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempFile(dir.join("alerting.sqlite"))
    }

    fn block_on<T>(future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(future)
    }

    fn change(group: &str, from: Option<State>, to: State, at: u64) -> Change {
        Change {
            monitor: "hot".into(),
            group: group.into(),
            from,
            to,
            at_unix_nano: at,
            connectors: Vec::new(),
            labels: String::new(),
        }
    }

    fn changes(path: &Path) -> Vec<(i64, String, String, i64)> {
        let conn = Connection::open(path).unwrap();
        let mut statement = conn
            .prepare("SELECT id, from_state, to_state, time FROM changes ORDER BY id")
            .unwrap();
        statement
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn assert_sqlite_source(error: Error) {
        assert!(matches!(error, Error::Store(_)));
        let source = std::error::Error::source(&error).unwrap();
        assert!(source.downcast_ref::<rusqlite::Error>().is_some());
    }

    #[test]
    fn a_store_failure_keeps_the_sqlite_error() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        store
            .0
            .lock()
            .unwrap()
            .execute_batch("DROP TABLE alerts")
            .unwrap();
        assert_sqlite_source(block_on(store.alerts()).unwrap_err());
    }

    #[test]
    fn an_outbox_failure_keeps_the_sqlite_error() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        store
            .0
            .lock()
            .unwrap()
            .execute_batch("DROP TABLE notifications")
            .unwrap();
        assert_sqlite_source(block_on(store.pending(10)).unwrap_err());
    }

    #[test]
    fn timestamps_round_trip_at_the_i64_boundary() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        let max = i64::MAX.cast_unsigned();
        block_on(store.record(vec![change("zero", None, State::Firing, 0)])).unwrap();
        block_on(store.record(vec![change("max", None, State::Firing, max)])).unwrap();
        let mut alerts = block_on(store.alerts()).unwrap();
        alerts.sort_by(|a, b| a.group.cmp(&b.group));
        assert_eq!(alerts[0].since_unix_nano, max);
        assert_eq!(alerts[1].since_unix_nano, 0);
    }

    #[test]
    fn a_timestamp_above_i64_max_is_a_store_error_and_writes_nothing() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        let too_big = i64::MAX.cast_unsigned() + 1;
        let batch = vec![
            change("a", None, State::Firing, 5),
            change("b", None, State::Firing, too_big),
        ];
        assert!(matches!(
            block_on(store.record(batch)),
            Err(Error::Store(_))
        ));
        assert!(block_on(store.alerts()).unwrap().is_empty());
        assert!(changes(&path).is_empty());
    }

    #[test]
    fn a_negative_stored_since_is_a_store_error() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        block_on(store.record(vec![change("a", None, State::Firing, 5)])).unwrap();
        store
            .0
            .lock()
            .unwrap()
            .execute_batch("UPDATE alerts SET since = -1")
            .unwrap();
        assert!(matches!(block_on(store.alerts()), Err(Error::Store(_))));
    }

    #[test]
    fn a_new_ok_alert_writes_no_change() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        block_on(store.record(vec![change("a", None, State::Ok, 5)])).unwrap();
        assert_eq!(block_on(store.alerts()).unwrap().len(), 1);
        assert!(changes(&path).is_empty());
    }

    #[test]
    fn a_new_firing_alert_writes_one_change_from_ok() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        let firing = change("a", None, State::Firing, 5);
        block_on(store.record(vec![firing.clone(), firing])).unwrap();
        assert_eq!(changes(&path), [(1, "ok".into(), "firing".into(), 5)]);
    }

    #[test]
    fn a_stale_from_state_is_a_no_op() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        block_on(store.record(vec![change("a", None, State::Firing, 5)])).unwrap();
        let stale = change("a", Some(State::Ok), State::Firing, 6);
        block_on(store.record(vec![stale])).unwrap();
        assert_eq!(changes(&path).len(), 1);
        assert_eq!(block_on(store.alerts()).unwrap()[0].since_unix_nano, 5);
    }

    #[test]
    fn states_survive_a_reopen_and_since_follows_a_change() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        block_on(store.record(vec![change("a", None, State::Firing, 5)])).unwrap();
        block_on(store.record(vec![change("a", Some(State::Firing), State::Ok, 9)])).unwrap();
        drop(store);
        let alerts = block_on(SqliteAlertStore::open(&path).unwrap().alerts()).unwrap();
        assert_eq!(
            alerts,
            [Alert {
                monitor: "hot".into(),
                group: "a".into(),
                state: State::Ok,
                since_unix_nano: 9,
                notification_failed: false,
            }]
        );
    }

    #[test]
    fn forget_drops_alerts_and_keeps_changes() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        block_on(store.record(vec![change("a", None, State::Firing, 5)])).unwrap();
        block_on(store.forget("hot".into())).unwrap();
        assert!(block_on(store.alerts()).unwrap().is_empty());
        assert_eq!(changes(&path).len(), 1);
    }

    #[test]
    fn forget_alerts_drops_only_the_named_no_data_alerts() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        block_on(store.record(vec![
            change("a", None, State::NoData, 5),
            change("b", None, State::NoData, 5),
            change("c", None, State::Firing, 5),
        ]))
        .unwrap();
        let before = changes(&path).len();
        block_on(store.forget_alerts("hot".into(), vec!["a".into(), "c".into()])).unwrap();
        let mut left: Vec<_> = block_on(store.alerts())
            .unwrap()
            .into_iter()
            .map(|a| a.group)
            .collect();
        left.sort();
        assert_eq!(left, ["b", "c"]);
        assert_eq!(changes(&path).len(), before);
    }

    #[test]
    fn change_ids_increase_and_the_schema_is_version_three() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        block_on(store.record(vec![
            change("a", None, State::Firing, 5),
            change("a", Some(State::Firing), State::Ok, 6),
            change("a", Some(State::Ok), State::Firing, 7),
        ]))
        .unwrap();
        let ids: Vec<i64> = changes(&path).iter().map(|c| c.0).collect();
        assert_eq!(ids.len(), 3);
        assert!(ids.windows(2).all(|w| w[0] < w[1]));
        let version: i64 = Connection::open(&*path)
            .unwrap()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 3);
    }

    fn with_connectors(mut c: Change, names: &[&str]) -> Change {
        c.connectors = names.iter().map(std::string::ToString::to_string).collect();
        c.labels = "host=a".into();
        c
    }

    fn pending(store: &SqliteAlertStore, limit: usize) -> Vec<Notification> {
        block_on(store.pending(limit)).unwrap()
    }

    #[test]
    fn a_firing_change_queues_one_row_per_connector() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        let firing = with_connectors(change("a", None, State::Firing, 5), &["a", "b"]);
        block_on(store.record(vec![firing])).unwrap();
        let rows = pending(&store, 10);
        let queued: Vec<_> = rows.iter().map(|n| (n.connector.as_str(), n.to)).collect();
        assert_eq!(queued, [("a", State::Firing), ("b", State::Firing)]);
        assert_eq!(rows[0].labels, "host=a");
        assert_eq!((rows[0].created_unix_nano, rows[0].next_unix_nano), (5, 5));
    }

    #[test]
    fn a_new_ok_alert_and_a_stale_change_queue_nothing() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        block_on(store.record(vec![with_connectors(
            change("a", None, State::Ok, 5),
            &["a"],
        )]))
        .unwrap();
        assert!(pending(&store, 10).is_empty());
        block_on(store.record(vec![change("b", None, State::Firing, 5)])).unwrap();
        let stale = with_connectors(change("b", Some(State::Ok), State::Firing, 6), &["a"]);
        block_on(store.record(vec![stale])).unwrap();
        assert!(pending(&store, 10).is_empty());
    }

    #[test]
    fn a_new_no_data_alert_writes_a_change_and_queues_a_row() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        let nodata = with_connectors(change("a", None, State::NoData, 5), &["a"]);
        block_on(store.record(vec![nodata])).unwrap();
        assert_eq!(changes(&path), [(1, "ok".into(), "no_data".into(), 5)]);
        let rows = pending(&store, 10);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].to, State::NoData);
    }

    #[test]
    fn a_row_keeps_its_group_and_the_state_it_came_from() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        block_on(store.record(vec![with_connectors(
            change("a", None, State::Firing, 5),
            &["a"],
        )]))
        .unwrap();
        let back = with_connectors(change("a", Some(State::Firing), State::Ok, 9), &["a"]);
        block_on(store.record(vec![back])).unwrap();
        let rows = pending(&store, 10);
        assert_eq!((rows[0].to, rows[0].from), (State::Firing, State::Ok));
        assert_eq!((rows[1].to, rows[1].from), (State::Ok, State::Firing));
        assert_eq!(rows[1].group, "a");
    }

    #[test]
    fn a_no_data_recovery_queues_a_row_to_ok() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        block_on(store.record(vec![change("a", None, State::NoData, 5)])).unwrap();
        let back = with_connectors(change("a", Some(State::NoData), State::Ok, 9), &["a"]);
        block_on(store.record(vec![back])).unwrap();
        let rows = pending(&store, 10);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].to, State::Ok);
    }

    #[test]
    fn a_no_data_state_survives_a_reopen() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        block_on(store.record(vec![change("a", None, State::NoData, 5)])).unwrap();
        drop(store);
        let store = SqliteAlertStore::open(&path).unwrap();
        assert_eq!(block_on(store.alerts()).unwrap()[0].state, State::NoData);
    }

    #[test]
    fn a_recovery_queues_a_row_to_ok() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        block_on(store.record(vec![change("a", None, State::Firing, 5)])).unwrap();
        let back = with_connectors(change("a", Some(State::Firing), State::Ok, 9), &["a"]);
        block_on(store.record(vec![back])).unwrap();
        let rows = pending(&store, 10);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].to, State::Ok);
    }

    #[test]
    fn the_outbox_survives_a_reopen() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        let firing = with_connectors(change("a", None, State::Firing, 5), &["a", "b", "c", "d"]);
        block_on(store.record(vec![firing])).unwrap();
        let ids: Vec<i64> = pending(&store, 10).iter().map(|n| n.id).collect();
        drop(store);
        let store = SqliteAlertStore::open(&path).unwrap();
        block_on(store.delivered(ids[0])).unwrap();
        block_on(store.retry(ids[1], 77)).unwrap();
        block_on(store.failed(ids[2], 88)).unwrap();
        drop(store);
        let rows = pending(&SqliteAlertStore::open(&path).unwrap(), 10);
        let left: Vec<(i64, u64)> = rows.iter().map(|n| (n.id, n.next_unix_nano)).collect();
        assert_eq!(left, [(ids[1], 77), (ids[3], 5)]);
    }

    #[test]
    fn prune_drops_old_history_and_keeps_the_rest() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        let mut old = with_connectors(change("a", None, State::Firing, 10), &["a", "b"]);
        old.labels = "old".into();
        let recent = with_connectors(change("b", None, State::Firing, 100), &["a", "b"]);
        block_on(store.record(vec![old, recent])).unwrap();
        let ids: Vec<i64> = pending(&store, 10).iter().map(|n| n.id).collect();
        block_on(store.failed(ids[0], 20)).unwrap();
        block_on(store.failed(ids[2], 200)).unwrap();
        block_on(store.prune(50)).unwrap();
        let left: Vec<i64> = pending(&store, 10).iter().map(|n| n.id).collect();
        assert_eq!(left, [ids[1], ids[3]]);
        assert_eq!(changes(&path).len(), 1);
        let failed: i64 = Connection::open(&*path)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM notifications WHERE failed = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(failed, 1);
    }

    fn failed_flags(store: &SqliteAlertStore) -> Vec<(String, bool)> {
        let mut flags: Vec<_> = block_on(store.alerts())
            .unwrap()
            .into_iter()
            .map(|a| (a.group, a.notification_failed))
            .collect();
        flags.sort();
        flags
    }

    #[test]
    fn an_alert_is_flagged_only_when_its_latest_notification_failed() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        let fire =
            |group: &str, at| with_connectors(change(group, None, State::Firing, at), &["a"]);
        block_on(store.record(vec![fire("a", 5), fire("b", 6), fire("c", 7)])).unwrap();
        assert_eq!(
            failed_flags(&store),
            [
                ("a".into(), false),
                ("b".into(), false),
                ("c".into(), false)
            ]
        );

        let ids: Vec<i64> = pending(&store, 10).iter().map(|n| n.id).collect();
        block_on(store.failed(ids[0], 50)).unwrap();
        block_on(store.delivered(ids[1])).unwrap();
        assert_eq!(
            failed_flags(&store),
            [("a".into(), true), ("b".into(), false), ("c".into(), false)]
        );

        let back = with_connectors(change("a", Some(State::Firing), State::Ok, 60), &["a"]);
        block_on(store.record(vec![back])).unwrap();
        assert_eq!(
            failed_flags(&store),
            [
                ("a".into(), false),
                ("b".into(), false),
                ("c".into(), false)
            ]
        );
    }

    #[test]
    fn pending_limits_each_connector_separately() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        let a = with_connectors(change("a", None, State::Firing, 5), &["a", "a", "a"]);
        let b = with_connectors(change("b", None, State::Firing, 6), &["b"]);
        block_on(store.record(vec![a, b])).unwrap();
        let rows = pending(&store, 2);
        let connectors: Vec<&str> = rows.iter().map(|n| n.connector.as_str()).collect();
        assert_eq!(connectors, ["a", "a", "b"]);
    }

    #[test]
    fn pending_respects_the_limit() {
        let path = temp_file();
        let store = SqliteAlertStore::open(&path).unwrap();
        let firing = with_connectors(change("a", None, State::Firing, 5), &["a", "a", "a"]);
        block_on(store.record(vec![firing])).unwrap();
        assert_eq!(pending(&store, 2).len(), 2);
    }

    fn version(path: &Path) -> i64 {
        Connection::open(path)
            .unwrap()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn a_version_one_file_gets_the_notifications_table() {
        let path = temp_file();
        {
            let conn = Connection::open(&*path).unwrap();
            conn.execute_batch(
                "CREATE TABLE alerts (monitor TEXT NOT NULL, group_labels TEXT NOT NULL, \
                 state TEXT NOT NULL, since INTEGER NOT NULL, \
                 PRIMARY KEY (monitor, group_labels)) WITHOUT ROWID; PRAGMA user_version = 1;",
            )
            .unwrap();
        }
        let store = SqliteAlertStore::open(&path).unwrap();
        assert!(pending(&store, 10).is_empty());
        assert_eq!(version(&path), 3);
    }

    #[test]
    fn a_version_two_file_backfills_from_state_from_its_changes() {
        let path = temp_file();
        {
            let conn = Connection::open(&*path).unwrap();
            conn.execute_batch(
                "CREATE TABLE changes (id INTEGER PRIMARY KEY AUTOINCREMENT, \
                 monitor TEXT NOT NULL, group_labels TEXT NOT NULL, \
                 from_state TEXT NOT NULL, to_state TEXT NOT NULL, time INTEGER NOT NULL); \
                 CREATE TABLE notifications (id INTEGER PRIMARY KEY AUTOINCREMENT, \
                 connector TEXT NOT NULL, monitor TEXT NOT NULL, group_labels TEXT NOT NULL, \
                 labels TEXT NOT NULL, to_state TEXT NOT NULL, created INTEGER NOT NULL, \
                 next_at INTEGER NOT NULL, failed INTEGER NOT NULL DEFAULT 0); \
                 INSERT INTO changes (monitor, group_labels, from_state, to_state, time) \
                 VALUES ('hot', 'a', 'ok', 'firing', 5), ('hot', 'a', 'firing', 'ok', 9); \
                 INSERT INTO notifications \
                 (connector, monitor, group_labels, labels, to_state, created, next_at) \
                 VALUES ('c', 'hot', 'a', 'host=a', 'firing', 5, 5), \
                 ('c', 'hot', 'a', 'host=a', 'ok', 9, 9); \
                 PRAGMA user_version = 2;",
            )
            .unwrap();
        }
        let store = SqliteAlertStore::open(&path).unwrap();
        let rows = pending(&store, 10);
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].to, rows[0].from), (State::Firing, State::Ok));
        assert_eq!((rows[1].to, rows[1].from), (State::Ok, State::Firing));
        assert_eq!(rows[1].group, "a");
        assert_eq!(version(&path), 3);
        drop(store);
        let again = pending(&SqliteAlertStore::open(&path).unwrap(), 10);
        assert_eq!(again, rows);
        assert_eq!(version(&path), 3);
    }
}
