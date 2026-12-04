use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use prost::Message;
use serde_json::Value;
use tinyobserve_telemetry_otlp::any_value::Value as Wire;
use tinyobserve_telemetry_otlp::{
    AnyValue, ExportLogsServiceRequest, ExportMetricsServiceRequest, Gauge, KeyValue, LogRecord,
    Metric, NumberDataPoint, Resource, ResourceLogs, ResourceMetrics, ScopeLogs, ScopeMetrics,
    metric, number_data_point,
};

mod common;

use common::eventually;

const NTFY_READ_TIMEOUT: Duration = Duration::from_secs(10);
const SEC: u64 = 1_000_000_000;

struct Server {
    child: Child,
    dir: PathBuf,
    ingest: SocketAddr,
    api: SocketAddr,
    lines: Receiver<String>,
}

impl Server {
    fn start(dir: &Path, ntfy: SocketAddr, no_data: bool) -> Self {
        Self::start_with_env(dir, ntfy, no_data, &[])
    }

    fn start_with_env(dir: &Path, ntfy: SocketAddr, no_data: bool, env: &[(&str, &str)]) -> Self {
        let connector = format!(
            "[[alerting.connectors]]\nname = \"phone\"\nserver = \"http://{ntfy}\"\ntopic = \"t\"\ntoken_env = \"NTFY_TOKEN\"\n"
        );
        Self::start_connector(dir, &connector, "\"host\"", no_data, env)
    }

    /// `connector` must define a connector named `phone`; `by` is the inside of the TOML `by` array.
    fn start_connector(
        dir: &Path,
        connector: &str,
        by: &str,
        no_data: bool,
        env: &[(&str, &str)],
    ) -> Self {
        let no_data = if no_data { "" } else { "no_data = false\n" };
        let config = dir.join("config.toml");
        fs::write(
            &config,
            format!(
                "[ingest]\nlisten = \"127.0.0.1:0\"\ntokens = [\"secret\"]\n\n[api]\nlisten = \"127.0.0.1:0\"\ntokens = [\"reader\"]\n\n[storage]\ndata_dir = {:?}\n\n[telemetry]\ndisk_cap_percent = 99\n\n{connector}\n[[alerting.monitors]]\nname = \"hot\"\ninterval_secs = 1\nconnectors = [\"phone\"]\ncondition = {{ comparison = \">\", threshold = 50 }}\nquery = {{ metric = \"temp\", by = [{by}], aggregation = \"max\", step_secs = 1 }}\n{no_data}",
                dir.join("data").display().to_string()
            ),
        )
        .unwrap();

        let mut command = Command::new(env!("CARGO_BIN_EXE_tinyobserve"));
        command
            .arg("--config")
            .arg(&config)
            .env("NTFY_TOKEN", "secret")
            .envs(env.iter().copied());
        let (mut child, lines) = common::spawn(command);
        let (ingest, api) = common::listening(&mut child, &lines, true);
        Self {
            child,
            dir: dir.to_path_buf(),
            ingest,
            api: api.unwrap(),
            lines,
        }
    }

    /// Returns the first line `pick` accepts, or `None` once `timeout` passes.
    fn wait_for<T>(&self, timeout: Duration, pick: impl FnMut(&str) -> Option<T>) -> Option<T> {
        common::wait_for(&self.lines, timeout, pick)
    }

    /// Rewrites the config, sends SIGHUP and returns the first `config reload` log line.
    fn hangup(&self, edit: impl FnOnce(&str) -> String) -> String {
        let path = self.dir.join("config.toml");
        let before = fs::read_to_string(&path).unwrap();
        let after = edit(&before);
        assert_ne!(before, after, "the edit changed nothing");
        fs::write(&path, after).unwrap();
        self.signal()
    }

    /// Sends SIGHUP and returns the first `config reload` log line.
    fn signal(&self) -> String {
        let pid = self.child.id().to_string();
        let status = Command::new("kill").args(["-HUP", &pid]).status().unwrap();
        assert!(status.success());
        self.wait_for(common::TIMEOUT, |line| {
            line.starts_with("config reload").then(|| line.to_string())
        })
        .expect("no config reload line")
    }

    /// Like `hangup`, but the reload must succeed.
    fn reload(&self, edit: impl FnOnce(&str) -> String) -> String {
        let line = self.hangup(edit);
        assert!(line.starts_with("config reloaded ("), "{line}");
        line
    }

    fn ingest_metrics(&self, metrics: Vec<Metric>) {
        let body = ExportMetricsServiceRequest {
            resource_metrics: vec![ResourceMetrics {
                resource: Some(Resource {
                    attributes: vec![attr("service.name", string("svc"))],
                }),
                scope_metrics: vec![ScopeMetrics {
                    scope: None,
                    metrics,
                }],
            }],
        }
        .encode_to_vec();
        let length = body.len().to_string();
        let (status, _) = exchange(
            self.ingest,
            "/v1/metrics",
            &[
                ("authorization", "Bearer secret"),
                ("content-type", "application/x-protobuf"),
                ("content-length", &length),
            ],
            &body,
        );
        assert_eq!(status, 200);
    }

    /// Ingests one log line every 0.1 s over `[from, from + secs)`.
    fn ingest_logs(&self, service: &str, severity_number: i32, from: u64, secs: u64) {
        let records: Vec<_> = (0..secs * 10)
            .map(|n| LogRecord {
                time_unix_nano: from + n * SEC / 10,
                severity_number,
                body: string("a line"),
                ..Default::default()
            })
            .collect();
        for batch in records.chunks(200) {
            let body = ExportLogsServiceRequest {
                resource_logs: vec![ResourceLogs {
                    resource: Some(Resource {
                        attributes: vec![attr("service.name", string(service))],
                    }),
                    scope_logs: vec![ScopeLogs {
                        scope: None,
                        log_records: batch.to_vec(),
                    }],
                }],
            }
            .encode_to_vec();
            let length = body.len().to_string();
            let (status, _) = exchange(
                self.ingest,
                "/v1/logs",
                &[
                    ("authorization", "Bearer secret"),
                    ("content-type", "application/x-protobuf"),
                    ("content-length", &length),
                ],
                &body,
            );
            assert_eq!(status, 200);
        }
    }

    fn alerts(&self, headers: &[(&str, &str)]) -> (u16, Value) {
        let mut headers = headers.to_vec();
        headers.push(("content-type", "application/json"));
        headers.push(("content-length", "0"));
        let (status, body) = exchange(self.api, "/api/alerts", &headers, b"");
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    fn dashboards(&self) -> (u16, Value) {
        let headers = [
            ("authorization", "Bearer reader"),
            ("content-type", "application/json"),
            ("content-length", "0"),
        ];
        let (status, body) = exchange(self.api, "/api/dashboards", &headers, b"");
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn exchange(addr: SocketAddr, path: &str, headers: &[(&str, &str)], body: &[u8]) -> (u16, Vec<u8>) {
    let mut head = format!("POST {path} HTTP/1.1\r\nhost: tinyobserve\r\nconnection: close\r\n");
    for (name, value) in headers {
        write!(head, "{name}: {value}\r\n").unwrap();
    }
    head.push_str("\r\n");
    let mut stream = TcpStream::connect(addr).unwrap();
    stream.set_read_timeout(Some(common::TIMEOUT)).unwrap();
    let _ = stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(body));
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("response has no header block");
    let status = String::from_utf8_lossy(&raw[..split])
        .split(' ')
        .nth(1)
        .expect("response has no status")
        .parse()
        .unwrap();
    (status, raw[split + 4..].to_vec())
}

fn now_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        .try_into()
        .unwrap()
}

fn string(value: &str) -> Option<AnyValue> {
    Some(AnyValue {
        value: Some(Wire::StringValue(value.into())),
    })
}

fn attr(key: &str, value: Option<AnyValue>) -> KeyValue {
    KeyValue {
        key: key.into(),
        value,
    }
}

fn temperature(time: u64, host: &str, value: i64) -> NumberDataPoint {
    NumberDataPoint {
        time_unix_nano: time,
        value: Some(number_data_point::Value::AsInt(value)),
        attributes: vec![attr("host", string(host))],
        ..Default::default()
    }
}

fn gauge(points: Vec<NumberDataPoint>) -> Metric {
    Metric {
        name: "temp".into(),
        unit: "1".into(),
        data: Some(metric::Data::Gauge(Gauge {
            data_points: points,
        })),
    }
}

fn fired(host: &str) -> impl Fn(&str) -> Option<()> {
    let group = format!("\"host\":{{\"s\":\"{host}\"}}");
    move |line| {
        (line.starts_with("alert hot ") && line.contains(&group) && line.ends_with("ok -> firing"))
            .then_some(())
    }
}

#[test]
fn a_hot_host_fires_once_and_survives_a_restart() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("alerting_restart");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let ntfy = FakeNtfy::start(200);
    let server = Server::start(&dir, ntfy.addr, false);
    let start = now_nanos() - 3 * SEC;
    let points: Vec<(u64, &str, i64)> = (0..630u64)
        .flat_map(|n| {
            let time = start + n * SEC / 10;
            [(time, "a", 90), (time, "b", 10)]
        })
        .collect();
    for batch in points.chunks(220) {
        let points = batch
            .iter()
            .map(|(time, host, value)| temperature(*time, host, *value))
            .collect();
        server.ingest_metrics(vec![gauge(points)]);
    }

    let mut b_fired = false;
    let a_fired = server.wait_for(common::TIMEOUT, |line| {
        b_fired |= fired("b")(line).is_some();
        fired("a")(line)
    });
    assert!(a_fired.is_some(), "host a never fired");
    assert!(!b_fired, "host b fired");
    drop(server);

    let server = Server::start(&dir, ntfy.addr, false);
    feed(&server, "b", 90, now_nanos() - SEC, 60);
    // b firing proves the evaluator ran after the restart, so a stayed quiet on purpose.
    let mut a_again = false;
    let b_fired = server.wait_for(common::TIMEOUT, |line| {
        a_again |= fired("a")(line).is_some();
        fired("b")(line)
    });
    assert!(b_fired.is_some(), "host b never fired after the restart");
    assert!(!a_again, "the restored alert fired again");
    drop(server);

    let conn = rusqlite::Connection::open(dir.join("data").join("alerting.sqlite")).unwrap();
    let changes: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM changes WHERE group_labels LIKE '%\"s\":\"a\"%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(changes, 1);
}

/// Records each POST (lowercased head and body) with the status it was answered with.
struct FakeNtfy {
    addr: SocketAddr,
    status: Arc<AtomicU16>,
    posts: Arc<Mutex<Vec<(String, u16)>>>,
}

impl FakeNtfy {
    fn start(status: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let fake = Self {
            addr: listener.local_addr().unwrap(),
            status: Arc::new(AtomicU16::new(status)),
            posts: Arc::default(),
        };
        let (status, posts) = (Arc::clone(&fake.status), Arc::clone(&fake.posts));
        thread::spawn(move || {
            for mut stream in listener.incoming().map_while(Result::ok) {
                stream.set_read_timeout(Some(NTFY_READ_TIMEOUT)).unwrap();
                let mut seen = Vec::new();
                let mut buf = [0u8; 1024];
                loop {
                    let n = stream.read(&mut buf).unwrap_or(0);
                    seen.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&seen).to_lowercase();
                    let complete = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                        let len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length: "))
                            .map_or(0, |v| v.trim().parse::<usize>().unwrap_or(0));
                        body.len() >= len
                    });
                    if n == 0 || complete {
                        break;
                    }
                }
                let code = status.load(Ordering::SeqCst);
                let reply =
                    format!("HTTP/1.1 {code} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                let text = String::from_utf8_lossy(&seen).into_owned();
                posts.lock().unwrap().push((text, code));
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        fake
    }

    fn accepted(&self, title: &str) -> Vec<String> {
        let title = format!("title: {title}");
        let posts = self.posts.lock().unwrap();
        posts
            .iter()
            .map(|(text, code)| (text.to_lowercase(), *code))
            .filter(|(text, code)| *code == 200 && text.contains(&title))
            .map(|(text, _)| text)
            .collect()
    }

    /// Raw text of every request answered with `code`, in arrival order.
    fn raw(&self, code: u16) -> Vec<String> {
        let posts = self.posts.lock().unwrap();
        posts
            .iter()
            .filter(|(_, answered)| *answered == code)
            .map(|(text, _)| text.clone())
            .collect()
    }
}

/// Ingests one point every 0.1 s over `[from, from + secs)`.
fn feed(server: &Server, host: &str, value: i64, from: u64, secs: u64) {
    let points: Vec<_> = (0..secs * 10)
        .map(|n| temperature(from + n * SEC / 10, host, value))
        .collect();
    for batch in points.chunks(200) {
        server.ingest_metrics(vec![gauge(batch.to_vec())]);
    }
}

/// Feeds again every 2 s until `pick` accepts a log line.
fn until_seen<T>(server: &Server, feed: impl Fn(), mut pick: impl FnMut(&str) -> Option<T>) -> T {
    let end = Instant::now() + common::TIMEOUT;
    while Instant::now() < end {
        feed();
        if let Some(found) = server.wait_for(Duration::from_secs(2), &mut pick) {
            return found;
        }
    }
    panic!("the expected log line never showed up");
}

fn group_created(line: &str) -> Option<()> {
    (line.starts_with("alert hot ") && line.ends_with("ok -> ok")).then_some(())
}

// Points reach into the future so a late flush still leaves data in the evaluated Step.
fn hot(server: &Server, host: &str) {
    feed(server, host, 90, now_nanos() - 3 * SEC, 60);
}

fn cold(server: &Server, host: &str) {
    let start = now_nanos();
    let points = (0..30u64)
        .map(|n| temperature(start + n * SEC / 10, host, 10))
        .collect();
    server.ingest_metrics(vec![gauge(points)]);
}

fn delivered_title(title: &str) -> impl Fn(&str) -> Option<()> {
    let title = format!("delivered: {title}");
    move |line| (line.starts_with("notification ") && line.ends_with(&title)).then_some(())
}

#[test]
fn a_firing_alert_is_notified_after_ntfy_comes_back_and_only_once() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("alerting_notify");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let db = dir.join("data").join("alerting.sqlite");
    let ntfy = FakeNtfy::start(500);

    let server = Server::start(&dir, ntfy.addr, false);
    hot(&server, "a");
    let retrying = server.wait_for(common::TIMEOUT, |line| {
        (line.starts_with("notification 1 to phone failed, retrying")).then_some(())
    });
    assert!(retrying.is_some(), "the failed send was never logged");
    drop(server);
    let rows = |sql: &str| -> i64 {
        rusqlite::Connection::open(&db)
            .unwrap()
            .query_row(sql, [], |row| row.get(0))
            .unwrap()
    };
    assert_eq!(rows("SELECT COUNT(*) FROM notifications"), 1);

    // The 500 pushed the retry 10 seconds out, so make it due instead of waiting.
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute("UPDATE notifications SET next_at = 0", [])
        .unwrap();
    ntfy.status.store(200, Ordering::SeqCst);
    let server = Server::start(&dir, ntfy.addr, false);
    assert!(
        server
            .wait_for(common::TIMEOUT, delivered_title("hot firing: host=a"))
            .is_some(),
        "the notification was never delivered"
    );
    drop(server);
    assert_eq!(rows("SELECT COUNT(*) FROM notifications"), 0);
    let sent = ntfy.accepted("hot firing: host=a");
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("priority: high"));
    assert!(sent[0].contains("authorization: bearer secret"));

    let server = Server::start(&dir, ntfy.addr, false);
    hot(&server, "b");
    assert!(
        server
            .wait_for(common::TIMEOUT, delivered_title("hot firing: host=b"))
            .is_some(),
        "host b was never notified"
    );
    assert_eq!(ntfy.accepted("hot firing: host=a").len(), 1);
}

fn start_firing(name: &str) -> Server {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let server = Server::start(&dir, FakeNtfy::start(200).addr, false);
    // The evaluator reads only the last complete second, so the points reach into the future.
    feed(&server, "a", 90, now_nanos(), 60);
    let fired = server.wait_for(common::TIMEOUT, fired("a"));
    assert!(fired.is_some(), "host a never fired");
    server
}

#[test]
fn alert_states_are_listed_for_a_read_token_or_cookie() {
    let server = start_firing("alerting_list");
    let cookie = "tinyobserve_session=726561646572";
    for headers in [("authorization", "Bearer reader"), ("cookie", cookie)] {
        let (status, body) = server.alerts(&[headers]);
        assert_eq!(status, 200);
        assert_eq!(body["monitors"][0]["name"], "hot");
        let alert = &body["monitors"][0]["alerts"][0];
        assert_eq!(alert["state"], "firing");
        let since: u64 = alert["since_unix_nano"].as_str().unwrap().parse().unwrap();
        assert!(since > 0);
        assert_eq!(alert["notification_failed"], false);
    }
}

#[test]
fn alert_states_are_refused_with_the_ingest_token_or_no_token() {
    let server = start_firing("alerting_refused");
    assert_eq!(server.alerts(&[("authorization", "Bearer secret")]).0, 401);
    assert_eq!(server.alerts(&[]).0, 401);
}

#[test]
fn a_silent_host_goes_no_data_and_recovers() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("alerting_no_data");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let ntfy = FakeNtfy::start(200);
    let server = Server::start(&dir, ntfy.addr, true);

    until_seen(&server, || cold(&server, "a"), group_created);
    let no_data = server.wait_for(common::TIMEOUT, delivered_title("hot no data: host=a"));
    assert!(no_data.is_some(), "the silent host never went no data");
    let (status, body) = server.alerts(&[("authorization", "Bearer reader")]);
    assert_eq!(status, 200);
    assert_eq!(body["monitors"][0]["alerts"][0]["state"], "no_data");

    feed(&server, "a", 10, now_nanos(), 60);
    let recovered = server.wait_for(common::TIMEOUT, delivered_title("hot recovered: host=a"));
    assert!(recovered.is_some(), "the host never recovered");
    let paged = ntfy.accepted("hot no data: host=a");
    assert_eq!(paged.len(), 1);
    assert!(paged[0].contains("priority: high"));
    let back = ntfy.accepted("hot recovered: host=a");
    assert!(!back.is_empty());
    assert!(back[0].contains("priority: default"));
}

#[test]
fn with_no_data_off_a_silent_host_sends_nothing() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("alerting_no_data_off");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let ntfy = FakeNtfy::start(200);
    let server = Server::start(&dir, ntfy.addr, false);

    until_seen(&server, || cold(&server, "a"), group_created);

    // b starts after a's last point, so b firing proves a silent Step was judged.
    feed(&server, "b", 90, now_nanos() + 4 * SEC, 60);
    let mut saw_no_data = false;
    let b_fired = server.wait_for(common::TIMEOUT, |line| {
        saw_no_data |= line.ends_with("-> no_data");
        delivered_title("hot firing: host=b")(line)
    });
    assert!(b_fired.is_some(), "host b was never notified");
    assert!(!saw_no_data, "host a went no data");
    assert!(ntfy.accepted("hot no data: host=a").is_empty());
}

#[test]
fn a_monitor_added_on_sighup_waits_a_full_step_before_no_data() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("alerting_added_monitor");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let ntfy = FakeNtfy::start(200);
    let server = Server::start(&dir, ntfy.addr, false);

    let sent = Instant::now();
    let line = server.reload(|config| {
        format!(
            "{config}\n[[alerting.monitors]]\nname = \"quiet\"\ninterval_secs = 1\ncondition = {{ comparison = \">\", threshold = 50 }}\nquery = {{ metric = \"silent\", aggregation = \"max\", step_secs = 5 }}\n"
        )
    });
    assert_eq!(
        line,
        "config reloaded (monitors: 2, connectors: 1, dashboards: 0)"
    );

    let judged = server.wait_for(common::TIMEOUT, |line| {
        line.starts_with("alert quiet ").then(|| line.to_string())
    });
    assert_eq!(
        judged.as_deref(),
        Some("alert quiet {} ok -> no_data"),
        "the added monitor was never evaluated"
    );
    assert!(
        sent.elapsed() >= Duration::from_secs(5),
        "judged before a full Step"
    );
}

fn count(db: &Path, sql: &str) -> i64 {
    rusqlite::Connection::open(db)
        .unwrap()
        .query_row(sql, [], |row| row.get(0))
        .unwrap()
}

#[test]
fn a_query_changed_on_sighup_forgets_the_firing_alert() {
    let server = start_firing("alerting_query_change");
    let reader = [("authorization", "Bearer reader")];
    let (_, body) = server.alerts(&reader);
    assert_eq!(body["monitors"][0]["alerts"][0]["state"], "firing");

    let line = server.reload(|c| c.replace("metric = \"temp\"", "metric = \"temp2\""));
    assert_eq!(
        line,
        "config reloaded (monitors: 1, connectors: 1, dashboards: 0)"
    );

    eventually(|| {
        let (status, body) = server.alerts(&reader);
        (status == 200 && body["monitors"][0]["alerts"] == serde_json::json!([])).then_some(())
    });
    let db = server.dir.join("data").join("alerting.sqlite");
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM alerts WHERE monitor = 'hot'"),
        0
    );
}

#[test]
fn a_dashboard_edited_on_sighup_is_served_and_a_broken_one_keeps_the_old() {
    let dir = fresh_dir("alerting_dashboards");
    let server = Server::start(&dir, FakeNtfy::start(200).addr, false);
    assert_eq!(
        server.dashboards(),
        (200, serde_json::json!({"dashboards": []}))
    );

    let panel = "\n[[dashboards.panels]]\nkind = \"timeseries\"\n\n[dashboards.panels.query]\nmetric = \"m\"\naggregation = \"sum\"\n";
    let line = server.reload(|config| {
        format!("{config}\n[[dashboards]]\nname = \"a\"\ntitle = \"A\"\nrange = \"1h\"\n{panel}")
    });
    assert_eq!(
        line,
        "config reloaded (monitors: 1, connectors: 1, dashboards: 1)"
    );
    let (status, body) = server.dashboards();
    assert_eq!(status, 200);
    assert_eq!(body["dashboards"][0]["name"], "a");
    let reader = [("authorization", "Bearer reader")];
    let monitors = server.alerts(&reader).1["monitors"].clone();
    assert_eq!(monitors[0]["name"], "hot");

    let line = server.hangup(|config| {
        config
            .replace("aggregation = \"sum\"", "aggregation = \"median\"")
            .replace("name = \"hot\"", "name = \"cold\"")
    });
    assert!(
        line.starts_with(
            "config reload failed, keeping monitors: 1, connectors: 1, dashboards: 1: "
        ) && line.contains("dashboards[0].panels[0]"),
        "{line}"
    );
    assert_eq!(server.dashboards().1["dashboards"][0]["name"], "a");
    assert_eq!(server.alerts(&reader).1["monitors"], monitors);
}

#[test]
fn dashboard_files_are_added_changed_and_removed_on_sighup() {
    let dir = fresh_dir("alerting_dashboard_files");
    let server = Server::start(&dir, FakeNtfy::start(200).addr, false);
    let none = (200, serde_json::json!({"dashboards": []}));
    assert_eq!(server.dashboards(), none);

    let file = |title: &str, metric: &str| {
        format!(
            "title = \"{title}\"\nrange = \"1h\"\n[[panels]]\nkind = \"timeseries\"\n[panels.query]\nmetric = \"{metric}\"\naggregation = \"sum\"\n"
        )
    };
    let files = dir.join("dashboards");
    fs::create_dir(&files).unwrap();
    fs::write(files.join("a.toml"), file("A", "m")).unwrap();
    assert_eq!(
        server.signal(),
        "config reloaded (monitors: 1, connectors: 1, dashboards: 1)"
    );
    let (status, body) = server.dashboards();
    assert_eq!(status, 200);
    assert_eq!(body["dashboards"][0]["name"], "a");
    assert_eq!(body["dashboards"][0]["title"], "A");

    fs::write(files.join("a.toml"), file("A2", "m")).unwrap();
    assert!(server.signal().starts_with("config reloaded ("));
    assert_eq!(server.dashboards().1["dashboards"][0]["title"], "A2");

    fs::write(files.join("b.toml"), file("B", "")).unwrap();
    let line = server.signal();
    assert!(
        line.starts_with("config reload failed")
            && line.contains("b.toml")
            && line.contains("panels[0].query.metric"),
        "{line}"
    );
    let (_, body) = server.dashboards();
    assert_eq!(body["dashboards"].as_array().unwrap().len(), 1);
    assert_eq!(body["dashboards"][0]["title"], "A2");

    fs::remove_file(files.join("b.toml")).unwrap();
    fs::remove_file(files.join("a.toml")).unwrap();
    assert_eq!(
        server.signal(),
        "config reloaded (monitors: 1, connectors: 1, dashboards: 0)"
    );
    assert_eq!(server.dashboards(), none);
}

#[test]
fn a_notification_failing_for_24_hours_is_marked_failed() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("alerting_gave_up");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let ntfy = FakeNtfy::start(500);
    let server = Server::start(&dir, ntfy.addr, false);
    hot(&server, "a");
    let retrying = server.wait_for(common::TIMEOUT, |line| {
        line.starts_with("notification 1 to phone failed, retrying")
            .then_some(())
    });
    assert!(retrying.is_some(), "the failed send was never logged");
    drop(server);

    // Age the notification and its alert together so the join on created = since still matches.
    let db = dir.join("data").join("alerting.sqlite");
    let conn = rusqlite::Connection::open(&db).unwrap();
    let aged = (25 * 3600 * SEC).cast_signed();
    let notifications = conn
        .execute(
            "UPDATE notifications SET created = created - ?1, next_at = 0",
            [aged],
        )
        .unwrap();
    assert_eq!(notifications, 1);
    let alerts = conn
        .execute("UPDATE alerts SET since = since - ?1", [aged])
        .unwrap();
    assert_eq!(alerts, 1);
    drop(conn);

    let server = Server::start(&dir, ntfy.addr, false);
    let body = eventually(|| {
        let (_, body) = server.alerts(&[("authorization", "Bearer reader")]);
        (body["monitors"][0]["alerts"][0]["notification_failed"] == true).then_some(body)
    });
    assert_eq!(body["monitors"][0]["alerts"][0]["state"], "firing");
    drop(server);
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM notifications WHERE failed = 1"),
        1
    );
}

#[cfg(feature = "fault-injection")]
#[test]
fn the_periodic_cleanup_drops_month_old_history() {
    const DAY: i64 = 86_400 * SEC.cast_signed();
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("alerting_prune");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let ntfy = FakeNtfy::start(200);
    let server = Server::start_with_env(
        &dir,
        ntfy.addr,
        false,
        &[("TINYOBSERVE_FAULT_TICK_MS", "100")],
    );
    let db = server.dir.join("data").join("alerting.sqlite");
    let conn = rusqlite::Connection::open(&db).unwrap();
    let (old, young) = (
        now_nanos().cast_signed() - 31 * DAY,
        now_nanos().cast_signed() - 29 * DAY,
    );
    let change = "INSERT INTO changes (monitor, group_labels, from_state, to_state, time) \
                  VALUES (?1, '{}', 'ok', 'firing', ?2)";
    let failed = "INSERT INTO notifications \
                  (connector, monitor, group_labels, labels, to_state, created, next_at, failed) \
                  VALUES ('phone', ?1, '{}', '{}', 'firing', ?2, ?3, 1)";

    // The first prune can race with startup, so wait for one that ran after it.
    conn.execute(change, ("marker", old)).unwrap();
    eventually(|| {
        let left = count(&db, "SELECT COUNT(*) FROM changes WHERE monitor = 'marker'");
        (left == 0).then_some(())
    });

    conn.execute(change, ("old", old)).unwrap();
    conn.execute(change, ("young", young)).unwrap();
    conn.execute(failed, ("old", old - DAY, old)).unwrap();
    conn.execute(failed, ("young", young - DAY, young)).unwrap();
    eventually(|| {
        let left = count(
            &db,
            "SELECT (SELECT COUNT(*) FROM changes WHERE monitor = 'old') \
             + (SELECT COUNT(*) FROM notifications WHERE monitor = 'old')",
        );
        (left == 0).then_some(())
    });
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM changes WHERE monitor = 'young'"),
        1
    );
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM notifications WHERE monitor = 'young' AND failed = 1"
        ),
        1
    );
}

fn webhook_connector(addr: SocketAddr) -> String {
    format!(
        "[[alerting.connectors]]\ntype = \"webhook\"\nname = \"phone\"\nurl = \"http://{addr}/hook?x=1\"\ntoken_env = \"WEBHOOK_TOKEN\"\n"
    )
}

fn fresh_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn body_of(request: &str) -> Value {
    let body = request.split_once("\r\n\r\n").unwrap().1;
    serde_json::from_str(body).unwrap()
}

#[test]
fn a_webhook_receives_a_firing_and_a_recovery_with_the_documented_body() {
    let dir = fresh_dir("alerting_webhook");
    let hook = FakeNtfy::start(200);
    let server = Server::start_connector(
        &dir,
        &webhook_connector(hook.addr),
        "\"host\", \"zone\"",
        false,
        &[("WEBHOOK_TOKEN", "hook-token-value")],
    );
    // Hot points end before the cold ones start, so a Step never mixes them.
    let now = now_nanos();
    feed(&server, "a", 90, now - SEC, 4);
    feed(&server, "a", 10, now + 6 * SEC, 8);

    let posts = eventually(|| {
        let posts = hook.raw(200);
        (posts.len() >= 2).then_some(posts)
    });
    assert_eq!(posts.len(), 2, "{posts:?}");
    let head = posts[0].split_once("\r\n\r\n").unwrap().0.to_lowercase();
    assert!(head.starts_with("post /hook?x=1 http/1.1"), "{head}");
    assert!(head.contains("content-type: application/json"), "{head}");
    assert!(
        head.contains("authorization: bearer hook-token-value"),
        "{head}"
    );

    let (firing, recovery) = (body_of(&posts[0]), body_of(&posts[1]));
    let labels = serde_json::json!({"host": "a", "zone": null});
    for (body, previous, state) in [(&firing, "ok", "firing"), (&recovery, "firing", "ok")] {
        let mut keys: Vec<&str> = body
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "changed_unix_nano",
                "labels",
                "monitor",
                "previous_state",
                "state"
            ]
        );
        assert_eq!(body["monitor"], "hot");
        assert_eq!(body["labels"], labels);
        assert_eq!(body["previous_state"], previous);
        assert_eq!(body["state"], state);
    }
    let at = |body: &Value| -> u64 { body["changed_unix_nano"].as_str().unwrap().parse().unwrap() };
    assert!(at(&firing) > 0 && at(&recovery) > at(&firing));
    assert!(hook.raw(200).iter().all(|p| {
        p.to_lowercase()
            .contains("authorization: bearer hook-token-value")
    }));
}

#[test]
fn a_failing_webhook_is_retried_then_given_up_without_logging_its_token() {
    const TOKEN: &str = "hook-token-value";
    let dir = fresh_dir("alerting_webhook_gave_up");
    let hook = FakeNtfy::start(500);
    let start = |dir: &Path| {
        Server::start_connector(
            dir,
            &webhook_connector(hook.addr),
            "\"host\"",
            false,
            &[("WEBHOOK_TOKEN", TOKEN)],
        )
    };
    let mut logged: Vec<String> = Vec::new();
    let server = start(&dir);
    hot(&server, "a");
    let retrying = server.wait_for(common::TIMEOUT, |line| {
        logged.push(line.to_string());
        line.starts_with("notification 1 to phone failed, retrying")
            .then_some(())
    });
    assert!(retrying.is_some(), "the failed send was never logged");
    logged.extend(server.lines.try_iter());
    drop(server);

    let db = dir.join("data").join("alerting.sqlite");
    let conn = rusqlite::Connection::open(&db).unwrap();
    let aged = (25 * 3600 * SEC).cast_signed();
    conn.execute(
        "UPDATE notifications SET created = created - ?1, next_at = 0",
        [aged],
    )
    .unwrap();
    conn.execute("UPDATE alerts SET since = since - ?1", [aged])
        .unwrap();
    drop(conn);

    let server = start(&dir);
    let gave_up = server.wait_for(common::TIMEOUT, |line| {
        logged.push(line.to_string());
        line.contains("failed for 24 hours, giving up")
            .then_some(())
    });
    assert!(gave_up.is_some(), "the notification was never given up");
    eventually(|| {
        let (_, body) = server.alerts(&[("authorization", "Bearer reader")]);
        (body["monitors"][0]["alerts"][0]["notification_failed"] == true).then_some(())
    });
    logged.extend(server.lines.try_iter());
    drop(server);
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM notifications WHERE failed = 1"),
        1
    );
    assert!(
        logged.iter().all(|line| !line.contains(TOKEN)),
        "{logged:?}"
    );
    let saw = hook.raw(500);
    assert!(!saw.is_empty());
    assert!(saw.iter().all(|p| {
        p.to_lowercase()
            .contains(&format!("authorization: bearer {TOKEN}"))
    }));
}

#[test]
fn a_log_monitor_fires_on_errors_and_recovers_when_they_stop() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("alerting_logs");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let server = Server::start(&dir, FakeNtfy::start(200).addr, false);
    server.reload(|config| {
        format!(
            "{config}\n[[alerting.monitors]]\nname = \"errors\"\ninterval_secs = 1\ncondition = {{ comparison = \">=\", threshold = 1 }}\nquery = {{ signal = \"logs\", service = \"api\", min_severity = \"error\", by = [\"service.name\"], step_secs = 1 }}\n"
        )
    });

    // Short windows: the errors stop soon after the alert fires, so recovery is quick.
    let feed_logs = || {
        let from = now_nanos() - SEC;
        server.ingest_logs("api", 17, from, 5);
        server.ingest_logs("api", 9, from, 5);
        server.ingest_logs("db", 17, from, 5);
    };
    let api = "\"service.name\":{\"s\":\"api\"}";
    let mut unexpected = false;
    let mut watch = |line: &str| {
        let ours = line.starts_with("alert errors ");
        unexpected |= ours && (line.ends_with("-> no_data") || line.contains("\"s\":\"db\""));
        ours && line.contains(api)
    };
    until_seen(&server, feed_logs, |line| {
        (watch(line) && line.ends_with("ok -> firing")).then_some(())
    });
    let recovered = server.wait_for(common::TIMEOUT, |line| {
        (watch(line) && line.ends_with("firing -> ok")).then_some(())
    });
    assert!(recovered.is_some(), "the alert never recovered");
    assert!(!unexpected, "an errors alert went no_data or concerned db");
}
