use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use prost::Message;
use serde_json::{Value, json};
use tinyobserve_telemetry_otlp::any_value::Value as Wire;
use tinyobserve_telemetry_otlp::{
    AnyValue, ExportLogsServiceRequest, InstrumentationScope, KeyValue, LogRecord, Resource,
    ResourceLogs, ScopeLogs,
};

const DAY: u64 = 86_400_000_000_000;
const INGEST_AUTH: (&str, &str) = ("authorization", "Bearer secret");
const READER_AUTH: (&str, &str) = ("authorization", "Bearer reader");

struct Server {
    child: Child,
    ingest: SocketAddr,
    api: SocketAddr,
}

impl Server {
    fn start(test: &str) -> Server {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(test);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let config = dir.join("config.toml");
        fs::write(
            &config,
            format!(
                "[ingest]\nlisten = \"127.0.0.1:0\"\ntokens = [\"secret\"]\n\n[api]\nlisten = \"127.0.0.1:0\"\ntokens = [\"reader\"]\n\n[storage]\ndata_dir = {:?}\n\n[telemetry]\ndisk_cap_percent = 99\n",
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
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        let (mut ingest, mut api) = (None, None);
        let mut line = String::new();
        while ingest.is_none() || api.is_none() {
            line.clear();
            assert!(stderr.read_line(&mut line).unwrap() > 0, "server exited");
            let line = line.trim();
            if let Some(addr) = line.strip_prefix("api listening on ") {
                api = Some(addr.parse().unwrap());
            } else if let Some(addr) = line.strip_prefix("listening on ") {
                ingest = Some(addr.parse().unwrap());
            }
        }
        thread::spawn(move || {
            let _ = std::io::copy(&mut stderr, &mut std::io::sink());
        });
        Server {
            child,
            ingest: ingest.unwrap(),
            api: api.unwrap(),
        }
    }

    fn ingest(&self, service: &str, records: Vec<LogRecord>) {
        let body = ExportLogsServiceRequest {
            resource_logs: vec![ResourceLogs {
                resource: Some(Resource {
                    attributes: vec![attr("service.name", string(service))],
                }),
                scope_logs: vec![ScopeLogs {
                    scope: Some(InstrumentationScope {
                        name: "lib".into(),
                        version: "1.0".into(),
                    }),
                    log_records: records,
                }],
            }],
        }
        .encode_to_vec();
        let length = body.len().to_string();
        let response = exchange(
            self.ingest,
            "/v1/logs",
            &[
                INGEST_AUTH,
                ("content-type", "application/x-protobuf"),
                ("content-length", &length),
            ],
            &body,
        );
        assert_eq!(response.status, 200);
    }

    fn search_with(&self, headers: &[(&str, &str)], body: &Value) -> Response {
        let body = body.to_string();
        let length = body.len().to_string();
        let mut headers = headers.to_vec();
        headers.push(("content-type", "application/json"));
        headers.push(("content-length", &length));
        exchange(self.api, "/api/logs/search", &headers, body.as_bytes())
    }

    fn search(&self, body: Value) -> Response {
        let response = self.search_with(&[READER_AUTH], &body);
        assert_eq!(response.status, 200, "{}", response.text());
        response
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Response {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn logs(&self) -> Vec<Value> {
        let json: Value = serde_json::from_slice(&self.body).unwrap();
        json["logs"].as_array().unwrap().clone()
    }

    fn next_cursor(&self) -> Option<String> {
        let json: Value = serde_json::from_slice(&self.body).unwrap();
        json["next_cursor"].as_str().map(str::to_owned)
    }
}

fn exchange(addr: SocketAddr, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Response {
    request("POST", addr, path, headers, body)
}

fn request(
    method: &str,
    addr: SocketAddr,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Response {
    let mut head =
        format!("{method} {path} HTTP/1.1\r\nhost: tinyobserve\r\nconnection: close\r\n");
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
    parse(&raw)
}

fn parse(raw: &[u8]) -> Response {
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("response has no header block");
    let text = std::str::from_utf8(&raw[..split]).unwrap();
    let mut lines = text.split("\r\n");
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .map(|line| {
            let (name, value) = line.split_once(':').unwrap();
            (name.to_ascii_lowercase(), value.trim().to_owned())
        })
        .collect();
    Response {
        status,
        headers,
        body: raw[split + 4..].to_vec(),
    }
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

fn record(time: u64, severity: i32, body: &str, status: i64) -> LogRecord {
    LogRecord {
        time_unix_nano: time,
        severity_number: severity,
        body: string(body),
        attributes: vec![attr(
            "http.status_code",
            Some(AnyValue {
                value: Some(Wire::IntValue(status)),
            }),
        )],
        ..Default::default()
    }
}

fn times(logs: &[Value]) -> Vec<u64> {
    logs.iter()
        .map(|log| log["time_unix_nano"].as_str().unwrap().parse().unwrap())
        .collect()
}

fn range(now: u64) -> Value {
    json!({
        "start_unix_nano": (now - 3 * DAY).to_string(),
        "end_unix_nano": (now + DAY).to_string(),
    })
}

fn with(mut base: Value, extra: Value) -> Value {
    base.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    base
}

#[test]
fn search_returns_newest_first_and_pages() {
    let server = Server::start("search_pages");
    let now = now_nanos();
    let records = (1..=5).map(|i| record(now - i * 1000, 9, "hello", 200));
    server.ingest("svc", records.collect());

    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut body = with(range(now), json!({"limit": 2}));
        if let Some(cursor) = &cursor {
            body["cursor"] = json!(cursor);
        }
        let response = server.search(body);
        seen.extend(times(&response.logs()));
        cursor = response.next_cursor();
        if cursor.is_none() {
            break;
        }
    }
    let expected: Vec<u64> = (1..=5).map(|i| now - i * 1000).collect();
    assert_eq!(seen, expected);
}

#[test]
fn filters_narrow_the_results() {
    let server = Server::start("search_filters");
    let now = now_nanos();
    server.ingest(
        "a",
        vec![
            record(now - 4000, 9, "GET /health ok", 200),
            record(now - 3000, 13, "POST /pay failed", 500),
        ],
    );
    server.ingest(
        "b",
        vec![
            record(now - 2000, 17, "POST /pay failed", 500),
            record(now - 1000, 5, "debug noise", 200),
        ],
    );
    let count = |extra: Value| server.search(with(range(now), extra)).logs().len();

    assert_eq!(count(json!({})), 4);
    assert_eq!(count(json!({"service": "a"})), 2);
    assert_eq!(count(json!({"min_severity": "warn"})), 2);
    assert_eq!(count(json!({"attributes": {"http.status_code": 500}})), 2);
    assert_eq!(count(json!({"attributes": {"http.status_code": "500"}})), 0);
    assert_eq!(count(json!({"text": "FAILED"})), 2);
    let combined = json!({"service": "b", "min_severity": "warn", "text": "pay"});
    assert_eq!(count(combined), 1);
}

#[test]
fn correlation_id_finds_one_request() {
    let server = Server::start("search_correlation");
    let now = now_nanos();
    let records = (0..50)
        .map(|i| LogRecord {
            attributes: vec![attr("correlation_id", string(&format!("req-{i}")))],
            ..record(now - i * 1000, 9, "GET /health", 200)
        })
        .collect();
    server.ingest("timonier", records);

    let response = server.search(with(
        range(now),
        json!({"attributes": {"correlation_id": "req-25"}}),
    ));
    let logs = response.logs();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0]["attributes"]["correlation_id"], "req-25");
    assert_eq!(logs[0]["resource_attributes"]["service.name"], "timonier");
}

#[test]
fn search_spans_several_days() {
    let server = Server::start("search_days");
    let now = now_nanos();
    server.ingest(
        "svc",
        vec![
            record(now - 2 * DAY, 9, "old", 200),
            record(now - DAY, 9, "older", 200),
            record(now, 9, "new", 200),
        ],
    );

    let found = times(&server.search(range(now)).logs());
    assert_eq!(found, [now, now - DAY, now - 2 * DAY]);
}

#[test]
fn missing_wrong_or_ingest_token_is_refused() {
    let server = Server::start("search_auth");
    let now = now_nanos();
    for headers in [
        vec![],
        vec![("authorization", "Bearer wrong")],
        vec![INGEST_AUTH],
    ] {
        let response = server.search_with(&headers, &range(now));
        assert_eq!(response.status, 401);
        assert_eq!(response.header("www-authenticate"), Some("Bearer"));
    }
    assert_eq!(server.search(range(now)).status, 200);

    let refused = exchange(
        server.ingest,
        "/v1/logs",
        &[
            READER_AUTH,
            ("content-type", "application/x-protobuf"),
            ("content-length", "0"),
        ],
        b"",
    );
    assert_eq!(refused.status, 401);
}

#[test]
fn timestamps_are_strings_and_accept_both_forms() {
    let server = Server::start("search_timestamps");
    let time = 9_007_199_254_740_993u64;
    server.ingest("svc", vec![record(time, 9, "exact", 200)]);

    for (start, end) in [
        (json!(time - 10), json!(time + 10)),
        (
            json!((time - 10).to_string()),
            json!((time + 10).to_string()),
        ),
    ] {
        let response = server.search(json!({"start_unix_nano": start, "end_unix_nano": end}));
        let logs = response.logs();
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0]["time_unix_nano"], "9007199254740993");
    }
}

#[cfg(feature = "ui")]
#[test]
fn root_serves_the_web_ui() {
    let server = Server::start("ui_root");
    let response = request("GET", server.api, "/", &[], b"");
    assert_eq!(response.status, 200);
    let content_type = response.header("content-type").unwrap();
    assert!(content_type.starts_with("text/html"));
    assert!(response.text().contains("<html lang=\"en\""));
}

#[cfg(not(feature = "ui"))]
#[test]
fn root_is_not_found_without_the_ui() {
    let server = Server::start("ui_root_off");
    assert_eq!(request("GET", server.api, "/", &[], b"").status, 404);
}

#[test]
fn bad_request_gets_400() {
    let server = Server::start("search_bad_request");
    let response = server.search_with(
        &[READER_AUTH],
        &json!({"start_unix_nano": 10, "end_unix_nano": 10}),
    );
    assert_eq!(response.status, 400);
    assert!(response.text().contains("start must be before end"));
}
