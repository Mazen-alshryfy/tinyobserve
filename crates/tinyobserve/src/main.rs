mod config;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::config::Config;
use tinyobserve_alerting::{
    AlertStore, Connector, Dispatched, Error, Evaluator, KEEP, Notification, Notifier, Outbox,
    dispatch,
};
use tinyobserve_alerting_ntfy::NtfyNotifier;
use tinyobserve_alerting_sqlite::SqliteAlertStore;
use tinyobserve_alerting_webhook::WebhookNotifier;
use tinyobserve_telemetry::{
    DiskCap, DiskSpace, Ingest, PartitionStore, Retention, Search, SelfMetrics,
};
use tinyobserve_telemetry_sqlite::SqliteLogStore;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;

const RETENTION_INTERVAL: Duration = Duration::from_hours(1);
const DISK_CAP_INTERVAL: Duration = Duration::from_secs(10);
const EVALUATION_INTERVAL: Duration = Duration::from_secs(1);
const PRUNE_INTERVAL: Duration = Duration::from_hours(1);
const SELF_METRICS_INTERVAL: Duration = Duration::from_mins(1);

// Test-only tick override.
#[cfg(all(feature = "fault-injection", debug_assertions))]
fn interval(default: Duration) -> Duration {
    std::env::var("TINYOBSERVE_FAULT_TICK_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(default, Duration::from_millis)
}

#[cfg(not(all(feature = "fault-injection", debug_assertions)))]
fn interval(default: Duration) -> Duration {
    default
}

// Test-only: panic the named task after its first tick.
#[cfg(all(feature = "fault-injection", debug_assertions))]
fn fault_panic(task: &str) {
    let armed = std::env::var("TINYOBSERVE_FAULT_PANIC_TASK").is_ok_and(|name| name == task);
    assert!(!armed, "injected {task} task panic");
}

#[cfg(not(all(feature = "fault-injection", debug_assertions)))]
fn fault_panic(_task: &str) {}

fn parse_config_path<I>(args: I) -> Option<String>
where
    I: IntoIterator<Item = std::ffi::OsString>,
{
    let raw: Vec<std::ffi::OsString> = args.into_iter().collect();
    let [_, flag, path] = raw.as_slice() else {
        return None;
    };
    let flag = flag.to_str()?;
    let path = path.to_str()?;
    if flag != "--config" || path.is_empty() || path.starts_with('-') {
        return None;
    }
    Some(path.to_owned())
}

fn main() -> ExitCode {
    let mut args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let check = args.get(1).is_some_and(|arg| arg == "--check");
    if check {
        args.remove(1);
    }
    let Some(path) = parse_config_path(args) else {
        return usage();
    };
    let result = if check {
        Config::load(Path::new(&path)).map(|config| {
            eprintln!(
                "config ok ({}, dashboards: {})",
                counts(&config.alerting),
                config.dashboards.len()
            );
        })
    } else {
        Config::load(Path::new(&path)).and_then(|config| run(&path, config))
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(path: &str, config: Config) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()?;
    let _guard = runtime.enter();
    // Registered before the slow startup work so an early SIGHUP does not kill the process.
    let mut hangups = signal(SignalKind::hangup())?;
    // A container runs us as PID 1, which ignores signals that have no handler.
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let (alerting, live_alerting) = watch::channel(Arc::new(config.alerting));
    let (dashboards, live_dashboards) = watch::channel(config.dashboards);
    let path = PathBuf::from(path);
    runtime.spawn(async move {
        while hangups.recv().await.is_some() {
            let path = path.clone();
            let loaded = tokio::task::spawn_blocking(move || Config::load(&path))
                .await
                .map_err(anyhow::Error::from)
                .and_then(|loaded| loaded);
            match loaded {
                Ok(new) => {
                    let alerts = Arc::new(new.alerting);
                    eprintln!(
                        "config reloaded ({}, dashboards: {})",
                        counts(&alerts),
                        new.dashboards.len()
                    );
                    alerting.send_replace(alerts);
                    dashboards.send_replace(new.dashboards);
                }
                Err(err) => eprintln!(
                    "config reload failed, keeping {}, dashboards: {}: {err}",
                    counts(&alerting.borrow()),
                    dashboards.borrow().len()
                ),
            }
        }
    });

    let data_dir = &config.storage.data_dir;
    let store = SqliteLogStore::start(data_dir).map_err(|err| {
        anyhow::anyhow!("cannot use storage.data_dir {}: {err}", data_dir.display())
    })?;
    let cap_percent = config.telemetry.disk_cap_percent;
    let retention = Retention::new(store.clone(), config.telemetry.clone());
    runtime.block_on(apply_retention(&retention));
    let mut retention_task = runtime.spawn(async move {
        let period = interval(RETENTION_INTERVAL);
        let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        loop {
            ticks.tick().await;
            fault_panic("retention");
            apply_retention(&retention).await;
        }
    });
    let cap = DiskCap::new(store.clone(), store.clone(), cap_percent);
    let gate = cap.gate();
    let mut was_full = false;
    runtime.block_on(enforce_cap(&cap, &mut was_full));
    let mut disk_cap_task = runtime.spawn(async move {
        let period = interval(DISK_CAP_INTERVAL);
        let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        loop {
            ticks.tick().await;
            fault_panic("disk-cap");
            enforce_cap(&cap, &mut was_full).await;
        }
    });
    let alert_path = data_dir.join("alerting.sqlite");
    let alert_store = SqliteAlertStore::open(&alert_path).map_err(|err| {
        anyhow::anyhow!(
            "cannot open the alert store {}: {err}",
            alert_path.display()
        )
    })?;
    let alert_list = AlertList {
        store: alert_store.clone(),
        config: live_alerting.clone(),
    };
    let mut evaluator = runtime
        .block_on(Evaluator::start(store.clone(), alert_store.clone()))
        .map_err(|err| anyhow::anyhow!("cannot start the alert evaluator: {err}"))?;
    let alert_config = live_alerting.clone();
    runtime.spawn(async move {
        let mut ticks = tokio::time::interval(EVALUATION_INTERVAL);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            let config = Arc::clone(&alert_config.borrow());
            let ticked = evaluator.tick(&config, now_nanos()).await;
            for change in ticked.changes {
                let from = change.from.map_or("ok", |state| state.as_str());
                eprintln!(
                    "alert {} {} {from} -> {}",
                    change.monitor,
                    change.group,
                    change.to.as_str()
                );
            }
            for (name, err) in ticked.failures {
                eprintln!("monitor {name} evaluation failed: {err}");
            }
        }
    });
    let notify_config = live_alerting.clone();
    runtime.spawn(async move {
        let env = |key: &str| std::env::var(key).ok();
        let notifier = Notifiers {
            ntfy: NtfyNotifier::new(env),
            webhook: WebhookNotifier::new(env),
        };
        let mut ticks = tokio::time::interval(EVALUATION_INTERVAL);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_prune: Option<tokio::time::Instant> = None;
        let prune_every = interval(PRUNE_INTERVAL);
        loop {
            ticks.tick().await;
            if last_prune.is_none_or(|at| at.elapsed() >= prune_every) {
                last_prune = Some(tokio::time::Instant::now());
                let before =
                    now_nanos().saturating_sub(u64::try_from(KEEP.as_nanos()).unwrap_or(u64::MAX));
                if let Err(err) = alert_store.prune(before).await {
                    eprintln!("notification prune failed: {err}");
                }
            }
            let config = Arc::clone(&notify_config.borrow());
            match dispatch(&alert_store, &notifier, &config, now_nanos()).await {
                Ok(dispatched) => dispatched.iter().for_each(log_dispatched),
                Err(err) => eprintln!("notification dispatch failed: {err}"),
            }
        }
    });
    eprintln!("alerting loaded ({})", counts(&live_alerting.borrow()));
    let ingest_addr = config.ingest.listen;
    let ingest_service = Ingest::new(store.clone(), gate.clone(), config.telemetry);
    let self_metrics = SelfMetrics::new(store.clone(), ingest_service.counts(), gate, now_nanos());
    runtime.spawn(async move {
        let period = interval(SELF_METRICS_INTERVAL);
        let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        loop {
            ticks.tick().await;
            if let Err(err) = self_metrics.flush(now_nanos()).await {
                eprintln!("self-metrics flush failed: {err}");
            }
        }
    });
    let ingest = async move {
        tinyobserve_telemetry_otlp::serve(config.ingest, ingest_service)
            .await
            .map_err(|err| anyhow::anyhow!("cannot listen on ingest.listen {ingest_addr}: {err}"))
    };
    let watched = store.clone();
    let servers = async move {
        match config.api {
            Some(api) => {
                let api_addr = api.listen;
                let search = async move {
                    tinyobserve_telemetry_api::serve(
                        api,
                        Search::new(store),
                        assets(),
                        alert_list,
                        live_dashboards,
                    )
                    .await
                    .map_err(|err| anyhow::anyhow!("cannot listen on api.listen {api_addr}: {err}"))
                };
                tokio::try_join!(ingest, search).map(|_| ())
            }
            None => ingest.await,
        }
    };
    // Exiting non-zero lets systemd Restart=on-failure bring the storage threads back.
    runtime.block_on(async {
        tokio::select! {
            result = servers => result,
            () = watched.writer_stopped() => Err(anyhow::anyhow!("storage writer stopped")),
            () = watched.reader_stopped() => Err(anyhow::anyhow!("storage reader stopped")),
            _ = &mut retention_task => Err(anyhow::anyhow!("retention task stopped")),
            _ = &mut disk_cap_task => Err(anyhow::anyhow!("disk cap task stopped")),
            _ = terminate.recv() => {
                eprintln!("stopping on SIGTERM");
                Ok(())
            }
            _ = interrupt.recv() => {
                eprintln!("stopping on SIGINT");
                Ok(())
            }
        }
    })?;
    Ok(())
}

fn log_dispatched(dispatched: &Dispatched) {
    match dispatched {
        Dispatched::Delivered(n) => eprintln!(
            "notification {} to {} delivered: {}",
            n.id,
            n.connector,
            n.title()
        ),
        Dispatched::Retrying(n, err) => eprintln!(
            "notification {} to {} failed, retrying: {err}",
            n.id, n.connector
        ),
        Dispatched::Failed(n, err) => eprintln!(
            "notification {} to {} failed for 24 hours, giving up: {err}",
            n.id, n.connector
        ),
    }
}

/// Hands each Notification to the adapter of its Connector's type.
struct Notifiers {
    ntfy: NtfyNotifier,
    webhook: WebhookNotifier,
}

impl Notifier for Notifiers {
    async fn send(&self, connector: &Connector, notification: &Notification) -> Result<(), Error> {
        match connector {
            Connector::Ntfy(_) => self.ntfy.send(connector, notification).await,
            Connector::Webhook(_) => self.webhook.send(connector, notification).await,
        }
    }
}

struct AlertList {
    store: SqliteAlertStore,
    config: watch::Receiver<Arc<tinyobserve_alerting::Config>>,
}

impl tinyobserve_telemetry_api::Alerts for AlertList {
    async fn list(&self) -> Result<Vec<u8>, tinyobserve_telemetry_api::AlertsError> {
        use tinyobserve_telemetry_api::AlertsError;
        let config = Arc::clone(&self.config.borrow());
        let alerts = self
            .store
            .alerts()
            .await
            .map_err(|err| AlertsError::Store(Box::new(err)))?;
        serde_json::to_vec(&tinyobserve_alerting::overview(&config, alerts))
            .map_err(AlertsError::Encode)
    }
}

fn counts(alerting: &tinyobserve_alerting::Config) -> String {
    format!(
        "monitors: {}, connectors: {}",
        alerting.monitors.len(),
        alerting.connectors.len()
    )
}

fn now_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| u64::try_from(elapsed.as_nanos()).unwrap_or(0))
}

async fn apply_retention<S: PartitionStore>(retention: &Retention<S>) {
    if let Err(err) = retention.run(now_nanos()).await {
        eprintln!("retention failed: {err}");
    }
}

// ponytail: ingest can pass the cap by up to one tick, add a headroom margin if that matters
async fn enforce_cap<S: PartitionStore, D: DiskSpace>(cap: &DiskCap<S, D>, was_full: &mut bool) {
    if let Err(err) = cap.enforce(now_nanos()).await {
        eprintln!("disk cap failed: {err}");
    }
    let full = cap.gate().is_full();
    if full != *was_full {
        *was_full = full;
        if full {
            eprintln!("refusing ingest until the disk is under its cap");
        } else {
            eprintln!("disk back under cap, accepting ingest");
        }
    }
}

#[cfg(feature = "ui")]
fn assets() -> Option<tinyobserve_telemetry_api::Assets> {
    Some(tinyobserve_telemetry_ui::asset)
}

#[cfg(not(feature = "ui"))]
fn assets() -> Option<tinyobserve_telemetry_api::Assets> {
    None
}

fn usage() -> ExitCode {
    eprintln!("usage: tinyobserve [--check] --config <path>");
    ExitCode::from(2)
}

#[cfg(test)]
mod tests {
    use super::parse_config_path;
    use std::ffi::OsString;
    #[cfg(unix)]
    use std::os::unix::ffi::OsStringExt;

    #[test]
    fn parse_config_path_accepts_valid_config_flag() {
        let args = [
            OsString::from("tinyobserve"),
            OsString::from("--config"),
            OsString::from("/etc/tinyobserve/config.toml"),
        ];
        assert_eq!(
            parse_config_path(args).as_deref(),
            Some("/etc/tinyobserve/config.toml")
        );
    }

    #[test]
    fn parse_config_path_rejects_flag_as_path() {
        let args = [
            OsString::from("tinyobserve"),
            OsString::from("--config"),
            OsString::from("--check"),
        ];
        assert_eq!(parse_config_path(args), None);
    }

    #[cfg(unix)]
    #[test]
    fn parse_config_path_rejects_non_utf8_without_panicking() {
        let args = [
            OsString::from("tinyobserve"),
            OsString::from("--config"),
            OsString::from_vec(vec![0xff, 0xfe]),
        ];
        assert_eq!(parse_config_path(args), None);
    }
}
