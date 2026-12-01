use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use prost::Message;
use tinyobserve_telemetry_otlp::any_value::Value as Wire;
use tinyobserve_telemetry_otlp::{
    AnyValue, ExportMetricsServiceRequest, Gauge, KeyValue, Metric, NumberDataPoint, Resource,
    ResourceMetrics, ScopeMetrics, metric, number_data_point,
};

const SEC: u64 = 1_000_000_000;

struct Server {
    child: Child,
    ingest: SocketAddr,
    lines: Receiver<String>,
}

impl Server {
    fn start(dir: &Path, ntfy: SocketAddr) -> Server {
        let config = dir.join("config.toml");
        fs::write(
            &config,
            format!(
                "[ingest]\nlisten = \"127.0.0.1:0\"\ntokens = [\"secret\"]\n\n[storage]\ndata_dir = {:?}\n\n[telemetry]\ndisk_cap_percent = 99\n\n[[alerting.connectors]]\nname = \"phone\"\nserver = \"http://{ntfy}\"\ntopic = \"t\"\ntoken_env = \"NTFY_TOKEN\"\n\n[[alerting.monitors]]\nname = \"hot\"\ninterval_secs = 1\nconnectors = [\"phone\"]\ncondition = {{ comparison = \">\", threshold = 50 }}\nquery = {{ metric = \"temp\", by = [\"host\"], aggregation = \"max\", step_secs = 1 }}\n",
                dir.join("data").display().to_string()
            ),
        )
        .unwrap();

        let mut child = Command::new(env!("CARGO_BIN_EXE_tinyobserve"))
            .arg("--config")
            .arg(&config)
            .env("NTFY_TOKEN", "secret")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (sender, lines) = mpsc::channel();
        let stderr = BufReader::new(child.stderr.take().unwrap());
        thread::spawn(move || {
            for line in stderr.lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut server = Server {
            child,
            ingest: "127.0.0.1:0".parse().unwrap(),
            lines,
        };
        let addr = server
            .wait_for(Duration::from_secs(15), |line| {
                line.strip_prefix("listening on ").map(str::to_owned)
            })
            .expect("server did not start");
        server.ingest = addr.parse().unwrap();
        server
    }

    /// Returns the first line `pick` accepts, or `None` once `timeout` passes.
    fn wait_for<T>(&self, timeout: Duration, mut pick: impl FnMut(&str) -> Option<T>) -> Option<T> {
        let end = Instant::now() + timeout;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    if let Some(found) = pick(&line) {
                        return Some(found);
                    }
                }
                Err(RecvTimeoutError::Timeout) => return None,
                Err(RecvTimeoutError::Disconnected) => panic!("server exited"),
            }
        }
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
        let status = exchange(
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
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn exchange(addr: SocketAddr, path: &str, headers: &[(&str, &str)], body: &[u8]) -> u16 {
    let mut head = format!("POST {path} HTTP/1.1\r\nhost: tinyobserve\r\nconnection: close\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let _ = stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.write_all(body));
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    String::from_utf8_lossy(&raw)
        .split(' ')
        .nth(1)
        .expect("response has no status")
        .parse()
        .unwrap()
}

fn now_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64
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
    let server = Server::start(&dir, ntfy.addr);
    let start = now_nanos() - 3 * SEC;
    let points: Vec<(u64, &str, i64)> = (0..330u64)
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
    let a_fired = server.wait_for(Duration::from_secs(15), |line| {
        b_fired |= fired("b")(line).is_some();
        fired("a")(line)
    });
    assert!(a_fired.is_some(), "host a never fired");
    assert!(!b_fired, "host b fired");
    drop(server);

    let server = Server::start(&dir, ntfy.addr);
    let start = now_nanos() - SEC;
    let hot_b = (0..60u64)
        .map(|n| temperature(start + n * SEC / 10, "b", 90))
        .collect();
    server.ingest_metrics(vec![gauge(hot_b)]);
    // b firing proves the evaluator ran after the restart, so a stayed quiet on purpose.
    let mut a_again = false;
    let b_fired = server.wait_for(Duration::from_secs(15), |line| {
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
    fn start(status: u16) -> FakeNtfy {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let fake = FakeNtfy {
            addr: listener.local_addr().unwrap(),
            status: Arc::new(AtomicU16::new(status)),
            posts: Arc::default(),
        };
        let (status, posts) = (Arc::clone(&fake.status), Arc::clone(&fake.posts));
        thread::spawn(move || {
            for mut stream in listener.incoming().map_while(Result::ok) {
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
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
                let _ = stream.write_all(reply.as_bytes());
                let text = String::from_utf8_lossy(&seen).to_lowercase();
                posts.lock().unwrap().push((text, code));
            }
        });
        fake
    }

    fn accepted(&self, title: &str) -> Vec<String> {
        let title = format!("title: {title}");
        let posts = self.posts.lock().unwrap();
        posts
            .iter()
            .filter(|(text, code)| *code == 200 && text.contains(&title))
            .map(|(text, _)| text.clone())
            .collect()
    }
}

fn hot(server: &Server, host: &str) {
    let start = now_nanos() - 3 * SEC;
    // Points reach into the future so a late flush still leaves data in the evaluated Step.
    let points = (0..100u64)
        .map(|n| temperature(start + n * SEC / 10, host, 90))
        .collect();
    server.ingest_metrics(vec![gauge(points)]);
}

fn delivered(host: &str) -> impl Fn(&str) -> Option<()> {
    let title = format!("delivered: hot firing: host={host}");
    move |line| (line.starts_with("notification ") && line.ends_with(&title)).then_some(())
}

#[test]
fn a_firing_alert_is_notified_after_ntfy_comes_back_and_only_once() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("alerting_notify");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let db = dir.join("data").join("alerting.sqlite");
    let ntfy = FakeNtfy::start(500);

    let server = Server::start(&dir, ntfy.addr);
    hot(&server, "a");
    let retrying = server.wait_for(Duration::from_secs(15), |line| {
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
    let server = Server::start(&dir, ntfy.addr);
    assert!(
        server
            .wait_for(Duration::from_secs(15), delivered("a"))
            .is_some(),
        "the notification was never delivered"
    );
    drop(server);
    assert_eq!(rows("SELECT COUNT(*) FROM notifications"), 0);
    let sent = ntfy.accepted("hot firing: host=a");
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("priority: high"));
    assert!(sent[0].contains("authorization: bearer secret"));

    let server = Server::start(&dir, ntfy.addr);
    hot(&server, "b");
    assert!(
        server
            .wait_for(Duration::from_secs(15), delivered("b"))
            .is_some(),
        "host b was never notified"
    );
    assert_eq!(ntfy.accepted("hot firing: host=a").len(), 1);
}
