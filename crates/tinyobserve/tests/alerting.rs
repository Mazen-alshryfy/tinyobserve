use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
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
    fn start(dir: &Path) -> Server {
        let config = dir.join("config.toml");
        fs::write(
            &config,
            format!(
                "[ingest]\nlisten = \"127.0.0.1:0\"\ntokens = [\"secret\"]\n\n[storage]\ndata_dir = {:?}\n\n[telemetry]\ndisk_cap_percent = 99\n\n[[alerting.monitors]]\nname = \"hot\"\ninterval_secs = 1\nconnectors = []\ncondition = {{ comparison = \">\", threshold = 50 }}\nquery = {{ metric = \"temp\", by = [\"host\"], aggregation = \"max\", step_secs = 1 }}\n",
                dir.join("data").display().to_string()
            ),
        )
        .unwrap();

        let mut child = Command::new(env!("CARGO_BIN_EXE_tinyobserve"))
            .arg("--config")
            .arg(&config)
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

    let server = Server::start(&dir);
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

    let server = Server::start(&dir);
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
