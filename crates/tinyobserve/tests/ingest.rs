use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::mpsc::Receiver;
use std::time::{SystemTime, UNIX_EPOCH};

use flate2::Compression;
use flate2::write::GzEncoder;
use prost::Message;
use tinyobserve_telemetry as telemetry;
use tinyobserve_telemetry_otlp::any_value::Value;
use tinyobserve_telemetry_otlp::{
    AnyValue, Empty, ExportLogsServiceRequest, ExportLogsServiceResponse,
    ExportMetricsServiceRequest, ExportMetricsServiceResponse, ExportTraceServiceRequest,
    ExportTraceServiceResponse, Gauge, Histogram, HistogramDataPoint, InstrumentationScope,
    KeyValue, LogRecord, MAX_BODY_BYTES, MAX_DECODED_BYTES, MAX_ITEMS, MAX_POINTS, MAX_RECORDS,
    MAX_SPANS, Metric, NumberDataPoint, Resource, ResourceLogs, ResourceMetrics, ResourceSpans,
    ScopeLogs, ScopeMetrics, ScopeSpans, SetAside, Span, SpanEvent, SpanLink, SpanStatus, Status,
    Sum, Summary, SummaryDataPoint, ValueAtQuantile, metric, number_data_point,
};
use tinyobserve_telemetry_sqlite::SqliteStore;

mod common;

use common::eventually;

const AUTH: (&str, &str) = ("authorization", "Bearer secret");
const PROTO: (&str, &str) = ("content-type", "application/x-protobuf");
const LONG_TIMEOUT_SECS: u64 = 60;
const DAY: u64 = 86_400_000_000_000;
const HOUR: u64 = 3_600_000_000_000;
const TEST_DISK_CAP_PERCENT: u8 = 99;
#[cfg(feature = "fault-injection")]
const FAST_TICKS: (&str, &str) = ("TINYOBSERVE_FAULT_TICK_MS", "100");

struct Server {
    child: Child,
    addr: SocketAddr,
    data_dir: PathBuf,
    #[cfg_attr(not(feature = "fault-injection"), allow(dead_code))]
    lines: Receiver<String>,
}

impl Server {
    fn start(test: &str) -> Self {
        Self::start_with_timeout(test, LONG_TIMEOUT_SECS)
    }

    fn start_with_timeout(test: &str, read_timeout_secs: u64) -> Self {
        let _ = fs::remove_dir_all(PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(test));
        Self::launch(test, read_timeout_secs, TEST_DISK_CAP_PERCENT)
    }

    fn restart(self, test: &str) -> Self {
        self.restart_with_cap(test, TEST_DISK_CAP_PERCENT)
    }

    fn restart_with_cap(mut self, test: &str, disk_cap_percent: u8) -> Self {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
        Self::launch(test, LONG_TIMEOUT_SECS, disk_cap_percent)
    }

    fn day_files(&self, signal: &str) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.data_dir.join(signal))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.ends_with(".sqlite"))
            .collect();
        names.sort();
        names
    }

    fn launch(test: &str, read_timeout_secs: u64, disk_cap_percent: u8) -> Self {
        Self::launch_with_env(test, read_timeout_secs, disk_cap_percent, &[])
    }

    fn launch_with_env(
        test: &str,
        read_timeout_secs: u64,
        disk_cap_percent: u8,
        env: &[(&str, &str)],
    ) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(test);
        fs::create_dir_all(&dir).unwrap();
        let data_dir = dir.join("data");
        let config = dir.join("config.toml");
        fs::write(
            &config,
            format!(
                "[ingest]\nlisten = \"127.0.0.1:0\"\ntokens = [\"secret\", \"other\"]\nread_timeout_secs = {read_timeout_secs}\n\n[storage]\ndata_dir = {:?}\n\n[telemetry]\ndisk_cap_percent = {disk_cap_percent}\n",
                data_dir.display().to_string()
            ),
        )
        .unwrap();

        let mut command = Command::new(env!("CARGO_BIN_EXE_tinyobserve"));
        command
            .arg("--config")
            .arg(&config)
            .envs(env.iter().copied());
        let (mut child, lines) = common::spawn(command);
        let (addr, _) = common::listening(&mut child, &lines, false);
        Self {
            child,
            addr,
            data_dir,
            lines,
        }
    }

    fn post(&self, headers: &[(&str, &str)], body: &[u8]) -> Response {
        self.post_to("/v1/logs", headers, body)
    }

    fn post_to(&self, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Response {
        let mut headers = headers.to_vec();
        let length = body.len().to_string();
        headers.push(("content-length", &length));
        exchange(self.addr, "POST", path, &headers, body)
    }

    fn post_metrics(&self, body: &[u8]) -> Response {
        self.post_to("/v1/metrics", &[AUTH, PROTO], body)
    }

    fn post_traces(&self, body: &[u8]) -> Response {
        self.post_to("/v1/traces", &[AUTH, PROTO], body)
    }

    fn post_valid(&self, body: &[u8]) -> Response {
        self.post(&[AUTH, PROTO], body)
    }

    fn expect_ok(&self) {
        let response = self.post_valid(&timonier_batch(&[&unique_id()]));
        assert_eq!(response.status, 200);
    }

    fn stored_files(&self) -> usize {
        fs::read_dir(self.data_dir.join("logs")).unwrap().count()
    }

    fn stored_points(mut self) -> Vec<telemetry::Point> {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
        SqliteStore::open(&self.data_dir)
            .unwrap()
            .scan_metrics(0..i64::MAX as u64 + 1)
            .unwrap()
    }

    fn stored_spans(mut self, trace_id: &[u8]) -> Vec<telemetry::Span> {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
        SqliteStore::open(&self.data_dir)
            .unwrap()
            .scan_trace(trace_id)
            .unwrap()
    }

    fn stored(mut self) -> Vec<telemetry::LogRecord> {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
        SqliteStore::open(&self.data_dir)
            .unwrap()
            .scan(0..i64::MAX as u64)
            .unwrap()
    }
}

fn wait_for_exit(server: &mut Server) -> i32 {
    common::wait_for_exit(&mut server.child)
}

#[cfg(feature = "fault-injection")]
fn post_raw(server: &Server, body: &[u8]) -> Vec<u8> {
    let length = body.len().to_string();
    let mut stream = TcpStream::connect(server.addr).unwrap();
    stream.set_read_timeout(Some(common::TIMEOUT)).unwrap();
    let _ = stream
        .write_all(
            head(
                "POST",
                "/v1/logs",
                &[AUTH, PROTO, ("content-length", &length)],
            )
            .as_bytes(),
        )
        .and_then(|()| stream.write_all(body));
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    raw
}

#[cfg(feature = "fault-injection")]
fn fault_batch(severity_text: &str) -> Vec<u8> {
    export(vec![LogRecord {
        severity_text: severity_text.into(),
        ..timonier_record(0, &unique_id(), now_nanos(), 0)
    }])
}

#[cfg(feature = "fault-injection")]
fn exit_log(server: &mut Server) -> String {
    server.lines.iter().collect::<Vec<_>>().join("\n")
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

    fn status_message(&self) -> Status {
        Status::decode(self.body.as_slice()).unwrap()
    }
}

fn head(method: &str, path: &str, headers: &[(&str, &str)]) -> String {
    let mut head =
        format!("{method} {path} HTTP/1.1\r\nhost: tinyobserve\r\nconnection: close\r\n");
    for (name, value) in headers {
        write!(head, "{name}: {value}\r\n").unwrap();
    }
    head.push_str("\r\n");
    head
}

fn exchange(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Response {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream.set_read_timeout(Some(common::TIMEOUT)).unwrap();
    let _ = stream
        .write_all(head(method, path, headers).as_bytes())
        .and_then(|()| stream.write_all(body));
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

fn unique_id() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{}-{n}", std::process::id())
}

fn string(value: &str) -> Option<AnyValue> {
    Some(AnyValue {
        value: Some(Value::StringValue(value.into())),
    })
}

fn now_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        .try_into()
        .unwrap()
}

fn timonier_record(index: usize, id: &str, time: u64, observed: u64) -> LogRecord {
    LogRecord {
        time_unix_nano: time,
        observed_time_unix_nano: observed,
        severity_number: if index.is_multiple_of(2) { 9 } else { 13 },
        body: string(&format!("GET /health {id}")),
        attributes: vec![
            KeyValue {
                key: "correlation_id".into(),
                value: string(id),
            },
            KeyValue {
                key: "http.status_code".into(),
                value: Some(AnyValue {
                    value: Some(Value::IntValue(200)),
                }),
            },
        ],
        ..Default::default()
    }
}

fn timonier_batch(correlation_ids: &[&str]) -> Vec<u8> {
    let now = now_nanos();
    let records = correlation_ids
        .iter()
        .enumerate()
        .map(|(index, id)| timonier_record(index, id, now, 0))
        .collect();
    export(records)
}

fn export(records: Vec<LogRecord>) -> Vec<u8> {
    ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: Some(Resource {
                attributes: vec![
                    KeyValue {
                        key: "service.name".into(),
                        value: string("timonier"),
                    },
                    KeyValue {
                        key: "service.version".into(),
                        value: string("1.0.0"),
                    },
                ],
            }),
            scope_logs: vec![ScopeLogs {
                scope: Some(InstrumentationScope {
                    name: "timonier::http".into(),
                    version: String::new(),
                }),
                log_records: records,
            }],
        }],
    }
    .encode_to_vec()
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

fn correlation_ids(records: &[telemetry::LogRecord]) -> Vec<String> {
    records
        .iter()
        .map(|record| {
            let attribute = record
                .attributes
                .iter()
                .find(|attribute| attribute.key == "correlation_id")
                .unwrap();
            match attribute.value.as_ref().unwrap() {
                telemetry::AnyValue::String(id) => id.clone(),
                other => panic!("unexpected correlation_id {other:?}"),
            }
        })
        .collect()
}

#[test]
fn valid_token_is_accepted_and_stored() {
    let server = Server::start("valid_token");
    let id = unique_id();
    let response = server.post_valid(&timonier_batch(&[&id]));
    assert_eq!(response.status, 200);
    assert_eq!(
        response.header("content-type"),
        Some("application/x-protobuf")
    );
    assert!(response.body.is_empty());

    let records = server.stored();
    assert_eq!(correlation_ids(&records), [id]);
    let service = &records[0].resource_attributes[0];
    assert_eq!(service.key, "service.name");
    assert_eq!(
        service.value,
        Some(telemetry::AnyValue::String("timonier".into()))
    );
}

#[test]
fn every_configured_token_is_accepted() {
    let server = Server::start("two_tokens");
    for token in ["Bearer secret", "Bearer other"] {
        let body = timonier_batch(&[&unique_id()]);
        let response = server.post(&[("authorization", token), PROTO], &body);
        assert_eq!(response.status, 200);
    }
    assert_eq!(server.stored().len(), 2);
}

#[test]
fn a_retried_multi_day_batch_stores_each_log_once() {
    let server = Server::start("retried_multi_day_batch");
    let warm_up = unique_id();
    assert_eq!(server.post_valid(&timonier_batch(&[&warm_up])).status, 200);
    let today_file = server
        .data_dir
        .join("logs")
        .join(&server.day_files("logs")[0]);
    let conn = rusqlite::Connection::open(today_file).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER fail BEFORE INSERT ON logs BEGIN SELECT RAISE(ABORT, 'injected'); END",
    )
    .unwrap();

    let now = now_nanos();
    let ids = [unique_id(), unique_id(), unique_id(), unique_id()];
    let body = export(
        ids.iter()
            .enumerate()
            .map(|(index, id)| timonier_record(index, id, now - (index as u64 % 2) * DAY, 0))
            .collect(),
    );
    assert_eq!(server.post_valid(&body).status, 503);

    conn.execute_batch("DROP TRIGGER fail").unwrap();
    assert_eq!(server.post_valid(&body).status, 200);

    let mut stored = correlation_ids(&server.stored());
    stored.sort();
    let mut expected: Vec<String> = ids.into_iter().chain([warm_up]).collect();
    expected.sort();
    assert_eq!(stored, expected);
}

#[test]
fn out_of_window_logs_are_set_aside_and_the_rest_stored() {
    let server = Server::start("out_of_window_logs");
    let now = now_nanos();
    let ids = [unique_id(), unique_id(), unique_id()];
    let body = export(vec![
        timonier_record(0, &ids[0], now, 0),
        timonier_record(1, &ids[1], 1_000_000_000, 0),
        timonier_record(2, &ids[2], now + 2 * HOUR, 0),
    ]);
    assert_eq!(log_partial_success(&server.post_valid(&body)).0, 2);
    assert_eq!(correlation_ids(&server.stored()), [ids[0].clone()]);
}

#[test]
fn a_30_day_spread_of_logs_keeps_only_the_retention() {
    let server = Server::start("log_spread");
    let now = now_nanos();
    let records = (0..30)
        .map(|k| timonier_record(k, &unique_id(), now - k as u64 * DAY - HOUR, 0))
        .collect();
    assert_eq!(
        log_partial_success(&server.post_valid(&export(records))).0,
        23
    );
    assert!(server.day_files("logs").len() <= 8);
    assert_eq!(server.stored().len(), 7);
}

#[test]
fn gzip_body_is_accepted_and_stored() {
    let server = Server::start("gzip");
    let id = unique_id();
    let body = gzip(&timonier_batch(&[&id]));
    let response = server.post(&[AUTH, PROTO, ("content-encoding", "gzip")], &body);
    assert_eq!(response.status, 200);
    assert_eq!(correlation_ids(&server.stored()), [id]);
}

#[test]
fn empty_body_is_accepted_and_writes_nothing() {
    let server = Server::start("empty_body");
    let response = server.post_valid(&[]);
    assert_eq!(response.status, 200);
    assert_eq!(server.stored_files(), 0);
}

#[test]
fn content_type_parameters_are_ignored() {
    let server = Server::start("charset");
    let body = timonier_batch(&[&unique_id()]);
    let headers = [
        AUTH,
        ("content-type", "Application/X-Protobuf; charset=binary"),
    ];
    assert_eq!(server.post(&headers, &body).status, 200);
}

#[test]
fn wrong_or_missing_token_is_unauthorized() {
    let server = Server::start("unauthorized");
    let body = timonier_batch(&[&unique_id()]);
    for headers in [vec![("authorization", "Bearer nope"), PROTO], vec![PROTO]] {
        let response = server.post(&headers, &body);
        assert_eq!(response.status, 401);
        assert_eq!(response.header("www-authenticate"), Some("Bearer"));
    }
    assert_eq!(server.stored_files(), 0);
    server.expect_ok();
}

#[test]
fn get_is_method_not_allowed() {
    let server = Server::start("get");
    let response = exchange(server.addr, "GET", "/v1/logs", &[AUTH], &[]);
    assert_eq!(response.status, 405);
    assert_eq!(response.status_message().code, 12);
    server.expect_ok();
}

#[test]
fn other_signal_paths_are_not_found() {
    let server = Server::start("other_paths");
    let response = exchange(server.addr, "POST", "/v1/profiles", &[AUTH, PROTO], &[]);
    assert_eq!(response.status, 404);
    assert_eq!(response.status_message().code, 5);
    server.expect_ok();
}

#[test]
fn json_is_unsupported() {
    let server = Server::start("json");
    let response = server.post(&[AUTH, ("content-type", "application/json")], b"{}");
    assert_eq!(response.status, 415);
    server.expect_ok();
}

#[test]
fn unknown_content_encoding_is_unsupported() {
    let server = Server::start("brotli");
    let response = server.post(&[AUTH, PROTO, ("content-encoding", "br")], b"x");
    assert_eq!(response.status, 415);
    server.expect_ok();
}

#[test]
fn garbage_body_is_bad_request() {
    let server = Server::start("garbage");
    let response = server.post_valid(&[0xFF; 8]);
    assert_eq!(response.status, 400);
    let status = response.status_message();
    assert_eq!(status.code, 3);
    assert!(status.message.starts_with("malformed payload: "));
    server.expect_ok();
}

#[test]
fn declared_length_over_the_limit_is_refused_before_reading() {
    let server = Server::start("declared_length");
    let length = (MAX_BODY_BYTES + 1).to_string();
    let response = exchange(
        server.addr,
        "POST",
        "/v1/logs",
        &[AUTH, PROTO, ("content-length", &length)],
        &[],
    );
    assert_eq!(response.status, 413);
    assert_eq!(response.status_message().code, 8);
    server.expect_ok();
}

#[test]
fn chunked_body_over_the_limit_is_refused() {
    let server = Server::start("chunked");
    let mut body = Vec::new();
    let chunk = vec![0u8; 64 * 1024];
    let mut remaining = MAX_BODY_BYTES + 1;
    while remaining > 0 {
        let size = remaining.min(chunk.len());
        body.extend_from_slice(format!("{size:x}\r\n").as_bytes());
        body.extend_from_slice(&chunk[..size]);
        body.extend_from_slice(b"\r\n");
        remaining -= size;
    }
    body.extend_from_slice(b"0\r\n\r\n");
    let response = exchange(
        server.addr,
        "POST",
        "/v1/logs",
        &[AUTH, PROTO, ("transfer-encoding", "chunked")],
        &body,
    );
    assert_eq!(response.status, 413);
    server.expect_ok();
}

#[test]
fn too_many_nested_messages_are_refused() {
    let server = Server::start("many_items");
    let body = [0x0A, 0x00].repeat(MAX_ITEMS + 50_000);
    let response = server.post_valid(&body);
    assert_eq!(response.status, 413);
    server.expect_ok();
}

#[test]
fn too_many_log_records_are_refused() {
    let server = Server::start("many_records");
    let body = ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: None,
            scope_logs: vec![ScopeLogs {
                scope: None,
                log_records: vec![LogRecord::default(); MAX_RECORDS + 1],
            }],
        }],
    }
    .encode_to_vec();
    assert_eq!(server.post_valid(&body).status, 413);
    server.expect_ok();
}

#[test]
fn per_record_copies_of_scope_data_are_bounded() {
    let server = Server::start("scope_copies");
    let body = ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: None,
            scope_logs: vec![ScopeLogs {
                scope: Some(InstrumentationScope {
                    name: "x".repeat(1 << 20),
                    version: String::new(),
                }),
                log_records: vec![LogRecord::default(); 100],
            }],
        }],
    }
    .encode_to_vec();
    assert_eq!(server.post_valid(&body).status, 413);
    server.expect_ok();
}

// Translation checks the budget for every scope before ingestion looks at timestamps.
#[test]
fn oversized_scope_copies_win_over_a_bad_timestamp() {
    let server = Server::start("scope_copies_before_time");
    let bad_time = LogRecord {
        time_unix_nano: u64::MAX,
        ..Default::default()
    };
    let body = ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: None,
            scope_logs: vec![
                ScopeLogs {
                    scope: None,
                    log_records: vec![bad_time],
                },
                ScopeLogs {
                    scope: Some(InstrumentationScope {
                        name: "x".repeat(1 << 20),
                        version: String::new(),
                    }),
                    log_records: vec![LogRecord::default(); 100],
                },
            ],
        }],
    }
    .encode_to_vec();
    let response = server.post_valid(&body);
    assert_eq!(response.status, 413);
    assert_eq!(response.status_message().code, 8);
    server.expect_ok();
}

#[test]
fn gzip_bomb_is_refused() {
    let server = Server::start("bomb");
    let body = gzip(&vec![0u8; MAX_DECODED_BYTES + 1]);
    let response = server.post(&[AUTH, PROTO, ("content-encoding", "gzip")], &body);
    assert_eq!(response.status, 413);
    server.expect_ok();
}

fn stall_mid_body(server: &Server, count: usize) -> Vec<TcpStream> {
    let stalled_head = head(
        "POST",
        "/v1/logs",
        &[AUTH, PROTO, ("content-length", "1000")],
    );
    (0..count)
        .map(|_| {
            let mut stream = TcpStream::connect(server.addr).unwrap();
            stream.write_all(stalled_head.as_bytes()).unwrap();
            stream.write_all(&[0u8; 10]).unwrap();
            stream.flush().unwrap();
            stream
        })
        .collect()
}

// The server must close the connection, optionally after answering 408.
fn assert_closed_by_server(mut stream: TcpStream) {
    stream.set_read_timeout(Some(common::TIMEOUT)).unwrap();
    let mut raw = Vec::new();
    if let Err(err) = stream.read_to_end(&mut raw) {
        use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset};
        assert!(
            matches!(err.kind(), ConnectionReset | ConnectionAborted | BrokenPipe),
            "connection still open: {err}"
        );
    }
    if !raw.is_empty() {
        assert_eq!(parse(&raw).status, 408);
    }
}

#[test]
fn stalled_bodies_release_their_permits_after_the_read_timeout() {
    let server = Server::start_with_timeout("stalled_bodies", 5);
    let mut stalled = stall_mid_body(&server, 4);

    let body = timonier_batch(&[&unique_id()]);
    eventually(|| (server.post_valid(&body).status == 503).then_some(()));
    eventually(|| (server.post_valid(&body).status == 200).then_some(()));
    assert_closed_by_server(stalled.remove(0));
}

#[test]
fn stalled_headers_are_closed_after_the_read_timeout() {
    let server = Server::start_with_timeout("stalled_headers", 1);
    let mut stalled = TcpStream::connect(server.addr).unwrap();
    stalled
        .write_all(b"POST /v1/logs HTTP/1.1\r\nhost: tinyobserve\r\n")
        .unwrap();

    server.expect_ok();
    assert_closed_by_server(stalled);
}

#[test]
fn requests_beyond_the_in_flight_limit_get_service_unavailable() {
    let server = Server::start("no_permit");
    let mut stalled = stall_mid_body(&server, 4);

    let body = timonier_batch(&[&unique_id()]);
    let refused = eventually(|| {
        let response = server.post_valid(&body);
        (response.status == 503).then_some(response)
    });
    assert_eq!(refused.header("retry-after"), Some("1"));
    assert_eq!(refused.status_message().code, 14);

    stalled.clear();
    let accepted = eventually(|| {
        let response = server.post_valid(&body);
        (response.status == 200).then_some(response)
    });
    assert_eq!(accepted.status, 200);
}

#[test]
fn stop_signals_exit_cleanly_and_keep_confirmed_batches() {
    for (signal, test) in [("-TERM", "stop_sigterm"), ("-INT", "stop_sigint")] {
        let mut server = Server::start(test);
        let id = unique_id();
        assert_eq!(server.post_valid(&timonier_batch(&[&id])).status, 200);

        let pid = server.child.id().to_string();
        let killed = Command::new("kill").args([signal, &pid]).status().unwrap();
        assert!(killed.success());
        assert_eq!(wait_for_exit(&mut server), 0);

        let relaunched = Server::launch(test, LONG_TIMEOUT_SECS, TEST_DISK_CAP_PERCENT);
        assert_eq!(correlation_ids(&relaunched.stored()), [id]);
    }
}

#[test]
fn confirmed_logs_survive_kill_and_restart() {
    const TEST: &str = "survive_kill";
    let observed = now_nanos() - 2 * DAY;
    let server = Server::start(TEST);
    let mut confirmed = Vec::new();

    let ids = [unique_id(), unique_id()];
    let plain = timonier_batch(&[&ids[0], &ids[1]]);
    assert_eq!(server.post_valid(&plain).status, 200);
    confirmed.extend(ids.clone());

    let observed_only = [unique_id(), unique_id()];
    let records = observed_only
        .iter()
        .enumerate()
        .map(|(index, id)| timonier_record(index, id, 0, observed))
        .collect();
    assert_eq!(server.post_valid(&export(records)).status, 200);
    confirmed.extend(observed_only.clone());

    let both_zero = unique_id();
    let before = now_nanos();
    let records = vec![timonier_record(0, &both_zero, 0, 0)];
    assert_eq!(server.post_valid(&export(records)).status, 200);
    let after = now_nanos();
    confirmed.push(both_zero.clone());

    let server = server.restart(TEST);
    let last = unique_id();
    assert_eq!(server.post_valid(&timonier_batch(&[&last])).status, 200);
    confirmed.push(last);

    let records = server.stored();
    let mut found = correlation_ids(&records);
    found.sort();
    confirmed.sort();
    assert_eq!(found, confirmed);

    for (id, record) in correlation_ids(&records).iter().zip(&records) {
        if observed_only.contains(id) {
            assert_eq!(record.time_unix_nano, observed);
            assert_eq!(record.observed_time_unix_nano, observed);
        } else if *id == both_zero {
            assert!((before..=after).contains(&record.time_unix_nano));
            assert_eq!(record.observed_time_unix_nano, 0);
        }
    }
}

#[test]
fn a_full_disk_refuses_a_batch_before_reading_it() {
    const TEST: &str = "disk_full_early";
    let server = Server::start(TEST).restart_with_cap(TEST, 1);

    let promised = [AUTH, PROTO, ("content-length", "1000")];
    assert_disk_full(&exchange(server.addr, "POST", "/v1/logs", &promised, &[]));
    assert_disk_full(&server.post_valid(&[0xFF; 8]));
    assert_disk_full(&server.post_valid(&[]));
}

#[test]
fn a_refused_unread_body_does_not_poison_a_persistent_connection() {
    const TEST: &str = "disk_full_persistent";
    let server = Server::start(TEST).restart_with_cap(TEST, 1);
    let mut stream = TcpStream::connect(server.addr).unwrap();
    stream.set_read_timeout(Some(common::TIMEOUT)).unwrap();
    let request = "POST /v1/logs HTTP/1.1\r\nhost: tinyobserve\r\nauthorization: Bearer secret\r\n\
                   content-type: application/x-protobuf\r\ncontent-length: 10\r\n\r\nabcd";
    stream.write_all(request.as_bytes()).unwrap();

    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    assert_disk_full(&parse(&raw));
    assert!(
        !String::from_utf8_lossy(&raw).contains("400 Bad Request"),
        "body bytes were parsed as a request"
    );
}

#[test]
fn disk_above_cap_keeps_today_and_refuses_ingest() {
    const TEST: &str = "disk_cap";
    let server = Server::start(TEST);
    let (old_id, today_id, refused_id) = (unique_id(), unique_id(), unique_id());
    let records = vec![
        timonier_record(0, &old_id, now_nanos() - 3 * DAY, 0),
        timonier_record(1, &today_id, now_nanos(), 0),
    ];
    assert_eq!(server.post_valid(&export(records)).status, 200);
    let both = server.day_files("logs");
    assert_eq!(both.len(), 2);

    // A cap of 1 relies on the host disk being more than 1% used.
    let server = server.restart_with_cap(TEST, 1);
    assert_eq!(server.day_files("logs"), [both[1].clone()]);

    let refused = server.post_valid(&timonier_batch(&[&refused_id]));
    assert_eq!(refused.status, 503);
    assert_eq!(refused.header("retry-after"), Some("10"));
    let status = refused.status_message();
    assert_eq!(status.code, 14);
    assert_eq!(status.message, "disk is above its cap");

    let records = server.stored();
    assert_eq!(correlation_ids(&records), [today_id]);

    let server = Server::launch(TEST, LONG_TIMEOUT_SECS, TEST_DISK_CAP_PERCENT);
    server.expect_ok();
}

#[test]
fn expired_day_files_are_deleted_at_startup() {
    const TEST: &str = "retention_startup";
    let server = Server::start(TEST);
    server.expect_ok();
    let data = server.data_dir.clone();
    let today = fs::read_dir(data.join("logs"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .find(|name| name.to_string_lossy().ends_with(".sqlite"))
        .unwrap();

    for dir in ["metrics", "traces"] {
        fs::create_dir_all(data.join(dir)).unwrap();
    }
    for file in [
        "logs/1970-01-01.sqlite",
        "logs/1970-01-01.sqlite-wal",
        "logs/1970-01-01.sqlite-shm",
        "logs/notes.txt",
        "logs/1970-13-01.sqlite",
        "metrics/1970-01-01.sqlite",
        "traces/1970-01-01.sqlite",
        "traces/9999-12-31.sqlite",
    ] {
        fs::write(data.join(file), b"x").unwrap();
    }

    let server = server.restart(TEST);

    for gone in [
        "1970-01-01.sqlite",
        "1970-01-01.sqlite-wal",
        "1970-01-01.sqlite-shm",
    ] {
        assert!(!data.join("logs").join(gone).exists(), "{gone}");
    }
    assert!(data.join("logs").join(today).exists());
    for kept in [
        "logs/notes.txt",
        "logs/1970-13-01.sqlite",
        "metrics/1970-01-01.sqlite",
        "traces/1970-01-01.sqlite",
        "traces/9999-12-31.sqlite",
    ] {
        assert!(data.join(kept).exists(), "{kept}");
    }
    server.expect_ok();
}

#[test]
fn unknown_path_wins_over_a_missing_token() {
    let server = Server::start("path_before_token");
    let response = exchange(server.addr, "POST", "/v1/profiles", &[PROTO], &[]);
    assert_eq!(response.status, 404);
    assert_eq!(response.status_message().code, 5);
    server.expect_ok();
}

#[test]
fn method_wins_over_a_missing_token() {
    let server = Server::start("method_before_token");
    let response = exchange(server.addr, "GET", "/v1/logs", &[], &[]);
    assert_eq!(response.status, 405);
    assert_eq!(response.status_message().code, 12);
    server.expect_ok();
}

#[test]
fn token_wins_over_the_content_type() {
    let server = Server::start("token_before_type");
    let response = server.post(&[("content-type", "application/json")], b"{}");
    assert_eq!(response.status, 401);
    server.expect_ok();
}

#[test]
fn content_type_wins_over_the_declared_length() {
    let server = Server::start("type_before_length");
    let length = (MAX_BODY_BYTES + 1).to_string();
    let headers = [
        AUTH,
        ("content-type", "application/json"),
        ("content-length", &length),
    ];
    let response = exchange(server.addr, "POST", "/v1/logs", &headers, &[]);
    assert_eq!(response.status, 415);
    server.expect_ok();
}

#[test]
fn content_encoding_wins_over_the_declared_length() {
    let server = Server::start("encoding_before_length");
    let length = (MAX_BODY_BYTES + 1).to_string();
    let headers = [
        AUTH,
        PROTO,
        ("content-encoding", "br"),
        ("content-length", &length),
    ];
    let response = exchange(server.addr, "POST", "/v1/logs", &headers, &[]);
    assert_eq!(response.status, 415);
    assert_eq!(response.status_message().code, 3);
    server.expect_ok();
}

#[test]
fn declared_length_wins_over_the_in_flight_limit() {
    let server = Server::start("length_before_permit");
    let _stalled = stall_mid_body(&server, 4);
    let body = timonier_batch(&[&unique_id()]);
    eventually(|| (server.post_valid(&body).status == 503).then_some(()));

    let length = (MAX_BODY_BYTES + 1).to_string();
    let headers = [AUTH, PROTO, ("content-length", &length)];
    let response = exchange(server.addr, "POST", "/v1/logs", &headers, &[]);
    assert_eq!(response.status, 413);
    assert_eq!(response.status_message().code, 8);
}

fn attribute(key: &str, value: &str) -> KeyValue {
    KeyValue {
        key: key.into(),
        value: string(value),
    }
}

fn number_point(time: u64, value: i64) -> NumberDataPoint {
    NumberDataPoint {
        start_time_unix_nano: time - 1_000,
        time_unix_nano: time,
        value: Some(number_data_point::Value::AsInt(value)),
        attributes: vec![attribute("http.route", "/health")],
        ..Default::default()
    }
}

fn named(name: &str, unit: &str, data: metric::Data) -> Metric {
    Metric {
        name: name.into(),
        unit: unit.into(),
        data: Some(data),
    }
}

fn resource_metrics(service: &str, metrics: Vec<Metric>) -> ResourceMetrics {
    ResourceMetrics {
        resource: Some(Resource {
            attributes: vec![attribute("service.name", service)],
        }),
        scope_metrics: vec![ScopeMetrics {
            scope: None,
            metrics,
        }],
    }
}

fn export_metrics(resource_metrics: Vec<ResourceMetrics>) -> Vec<u8> {
    ExportMetricsServiceRequest { resource_metrics }.encode_to_vec()
}

fn timonier_metrics(now: u64) -> Vec<u8> {
    let sum = |monotonic, value| Sum {
        data_points: vec![number_point(now, value)],
        aggregation_temporality: 2,
        is_monotonic: monotonic,
    };
    let histogram = Histogram {
        data_points: vec![HistogramDataPoint {
            start_time_unix_nano: now - 1_000,
            time_unix_nano: now,
            count: 3,
            sum: Some(0.9),
            bucket_counts: vec![1, 1, 1, 0],
            explicit_bounds: vec![0.1, 0.5, 1.0],
            attributes: vec![attribute("http.route", "/health")],
            min: Some(0.1),
            max: Some(0.5),
            ..Default::default()
        }],
        aggregation_temporality: 2,
    };
    export_metrics(vec![resource_metrics(
        "timonier",
        vec![
            named(
                "process.memory.usage",
                "By",
                metric::Data::Gauge(Gauge {
                    data_points: vec![number_point(now, 1024)],
                }),
            ),
            named(
                "http.server.request.count",
                "1",
                metric::Data::Sum(sum(true, 10)),
            ),
            named(
                "http.server.request.duration",
                "s",
                metric::Data::Histogram(histogram),
            ),
            named(
                "db.client.connection.count",
                "1",
                metric::Data::Sum(sum(false, 4)),
            ),
        ],
    )])
}

fn gauge_metric(name: &str, now: u64, value: i64) -> Metric {
    named(
        name,
        "1",
        metric::Data::Gauge(Gauge {
            data_points: vec![number_point(now, value)],
        }),
    )
}

fn set_aside_metrics(exponential: usize) -> Vec<Metric> {
    vec![named(
        "e",
        "1",
        metric::Data::ExponentialHistogram(SetAside {
            data_points: vec![Empty {}; exponential],
        }),
    )]
}

const SUMMARY_NAME: &str = "go_gc_duration_seconds";
const SUMMARY_QUANTILES: [f64; 5] = [0.0, 0.25, 0.5, 0.75, 1.0];

fn summary_metric(name: &str, points: usize) -> Metric {
    let now = now_nanos();
    let data_points = (0..points as u64)
        .map(|i| SummaryDataPoint {
            start_time_unix_nano: now - 1_000,
            time_unix_nano: now + i,
            count: 10 + i,
            sum: 100.0 + i as f64,
            quantile_values: SUMMARY_QUANTILES
                .iter()
                .map(|q| ValueAtQuantile {
                    quantile: *q,
                    value: q * 10.0,
                })
                .collect(),
            attributes: vec![attribute("http.route", "/health")],
            flags: 0,
        })
        .collect();
    named(name, "s", metric::Data::Summary(Summary { data_points }))
}

fn find<'a>(points: &'a [telemetry::Point], name: &str) -> &'a telemetry::Point {
    points.iter().find(|point| &*point.name == name).unwrap()
}

fn service_of(point: &telemetry::Point) -> &telemetry::AnyValue {
    point.resource_attributes[0].value.as_ref().unwrap()
}

fn assert_disk_full(response: &Response) {
    assert_eq!(response.status, 503);
    assert_eq!(response.header("retry-after"), Some("10"));
    let status = response.status_message();
    assert_eq!(status.code, 14);
    assert_eq!(status.message, "disk is above its cap");
}

fn partial_success(response: &Response) -> (i64, String) {
    assert_eq!(response.status, 200);
    assert_eq!(
        response.header("content-type"),
        Some("application/x-protobuf")
    );
    let reply = ExportMetricsServiceResponse::decode(response.body.as_slice()).unwrap();
    let partial = reply.partial_success.unwrap();
    (partial.rejected_data_points, partial.error_message)
}

#[test]
fn out_of_window_points_are_set_aside_and_the_rest_stored() {
    let server = Server::start("out_of_window_points");
    let now = now_nanos();
    let body = export_metrics(vec![resource_metrics(
        "timonier",
        vec![
            gauge_metric("window.now", now, 1),
            gauge_metric("window.old", 1_000_000_000, 2),
            gauge_metric("window.future", now + 2 * HOUR, 3),
        ],
    )]);
    assert_eq!(partial_success(&server.post_metrics(&body)).0, 2);
    let stored = server.stored_points();
    let names: Vec<&str> = stored
        .iter()
        .map(|point| &*point.name)
        .filter(|name| name.starts_with("window."))
        .collect();
    assert_eq!(names, ["window.now"]);
}

#[test]
fn timonier_metrics_are_stored_with_none_set_aside() {
    let server = Server::start("metrics_stored");
    let response = server.post_metrics(&timonier_metrics(now_nanos()));
    assert_eq!(response.status, 200);
    assert_eq!(
        response.header("content-type"),
        Some("application/x-protobuf")
    );
    assert!(response.body.is_empty());

    let points = server.stored_points();
    assert_eq!(points.len(), 4);
    for point in &points {
        assert_eq!(
            service_of(point),
            &telemetry::AnyValue::String("timonier".into())
        );
        assert_eq!(
            point.attributes,
            [telemetry::KeyValue {
                key: "http.route".into(),
                value: Some(telemetry::AnyValue::String("/health".into())),
            }]
        );
    }
    let gauge = find(&points, "process.memory.usage");
    assert_eq!(&*gauge.unit, "By");
    assert_eq!(
        gauge.value,
        telemetry::PointValue::Gauge(telemetry::Number::Int(1024))
    );
    let sum = |monotonic, value| telemetry::PointValue::Sum {
        value: telemetry::Number::Int(value),
        monotonic,
        temporality: telemetry::Temporality::Cumulative,
    };
    assert_eq!(
        find(&points, "http.server.request.count").value,
        sum(true, 10)
    );
    assert_eq!(
        find(&points, "db.client.connection.count").value,
        sum(false, 4)
    );
    assert_eq!(
        find(&points, "http.server.request.duration").value,
        telemetry::PointValue::Histogram {
            histogram: telemetry::Histogram {
                count: 3,
                sum: Some(0.9),
                min: Some(0.1),
                max: Some(0.5),
                bucket_counts: vec![1, 1, 1, 0],
                explicit_bounds: vec![0.1, 0.5, 1.0],
            },
            temporality: telemetry::Temporality::Cumulative,
        }
    );
}

#[test]
fn gzip_metrics_are_accepted_and_stored() {
    let server = Server::start("metrics_gzip");
    let body = gzip(&timonier_metrics(now_nanos()));
    let response = server.post_to(
        "/v1/metrics",
        &[AUTH, PROTO, ("content-encoding", "gzip")],
        &body,
    );
    assert_eq!(response.status, 200);
    assert_eq!(server.stored_points().len(), 4);
}

#[test]
fn metrics_need_a_valid_token() {
    let server = Server::start("metrics_unauthorized");
    let body = timonier_metrics(now_nanos());
    for headers in [vec![("authorization", "Bearer nope"), PROTO], vec![PROTO]] {
        let response = server.post_to("/v1/metrics", &headers, &body);
        assert_eq!(response.status, 401);
        assert_eq!(response.header("www-authenticate"), Some("Bearer"));
    }
    assert!(server.day_files("metrics").is_empty());
    assert_eq!(server.post_metrics(&body).status, 200);
}

#[test]
fn too_many_data_points_are_refused() {
    let server = Server::start("metrics_many_points");
    let gauge = Gauge {
        data_points: vec![NumberDataPoint::default(); MAX_POINTS + 1],
    };
    let body = export_metrics(vec![resource_metrics(
        "timonier",
        vec![named("m", "1", metric::Data::Gauge(gauge))],
    )]);
    let response = server.post_metrics(&body);
    assert_eq!(response.status, 413);
    assert_eq!(response.status_message().code, 8);
    assert_eq!(
        server.post_metrics(&timonier_metrics(now_nanos())).status,
        200
    );
}

#[test]
fn mixed_batch_stores_summaries_and_sets_aside_exponential_histograms() {
    let server = Server::start("metrics_set_aside");
    let now = now_nanos();
    let mut metrics = vec![
        gauge_metric("kept", now, 1),
        summary_metric(SUMMARY_NAME, 1),
    ];
    metrics.extend(set_aside_metrics(2));
    let response =
        server.post_metrics(&export_metrics(vec![resource_metrics("timonier", metrics)]));
    let (rejected, message) = partial_success(&response);
    assert_eq!(rejected, 2);
    assert!(!message.is_empty());

    let points = server.stored_points();
    assert_eq!(points.len(), 2);
    assert_eq!(&*find(&points, "kept").name, "kept");
    assert_eq!(
        find(&points, SUMMARY_NAME).value,
        telemetry::PointValue::Summary(telemetry::Summary {
            count: 10,
            sum: 100.0,
            quantiles: vec![
                (0.0, 0.0),
                (0.25, 2.5),
                (0.5, 5.0),
                (0.75, 7.5),
                (1.0, 10.0)
            ],
        })
    );
}

#[test]
fn summaries_alone_get_no_partial_success() {
    let server = Server::start("metrics_summaries_alone");
    let body = export_metrics(vec![resource_metrics(
        "timonier",
        vec![summary_metric(SUMMARY_NAME, 2)],
    )]);
    let response = server.post_metrics(&body);
    assert_eq!(response.status, 200);
    let reply = ExportMetricsServiceResponse::decode(response.body.as_slice()).unwrap();
    assert!(reply.partial_success.is_none());
    assert_eq!(server.stored_points().len(), 2);
}

#[test]
fn same_metric_from_two_resources_stays_separate() {
    let server = Server::start("metrics_two_resources");
    let now = now_nanos();
    let body = export_metrics(vec![
        resource_metrics("a", vec![gauge_metric("m", now, 1)]),
        resource_metrics("b", vec![gauge_metric("m", now, 2)]),
    ]);
    assert_eq!(server.post_metrics(&body).status, 200);

    let points = server.stored_points();
    assert_eq!(points.len(), 2);
    let service = |name: &str| telemetry::AnyValue::String(name.into());
    let value = |point: &telemetry::Point| point.value.clone();
    assert_eq!(service_of(&points[0]), &service("a"));
    assert_eq!(
        value(&points[0]),
        telemetry::PointValue::Gauge(telemetry::Number::Int(1))
    );
    assert_eq!(service_of(&points[1]), &service("b"));
    assert_eq!(
        value(&points[1]),
        telemetry::PointValue::Gauge(telemetry::Number::Int(2))
    );
}

#[test]
fn disk_above_cap_covers_metrics() {
    const TEST: &str = "metrics_disk_cap";
    let server = Server::start(TEST);
    let now = now_nanos();
    let body = |time, value| {
        export_metrics(vec![resource_metrics(
            "timonier",
            vec![gauge_metric("m", time, value)],
        )])
    };
    assert_eq!(server.post_metrics(&body(now - 3 * DAY, 1)).status, 200);
    assert_eq!(server.post_metrics(&body(now, 2)).status, 200);
    let both = server.day_files("metrics");
    assert_eq!(both.len(), 2);

    // A cap of 1 relies on the host disk being more than 1% used.
    let server = server.restart_with_cap(TEST, 1);
    assert_eq!(server.day_files("metrics"), [both[1].clone()]);

    assert_disk_full(&server.post_metrics(&body(now, 3)));

    let points = server.stored_points();
    assert_eq!(points.len(), 1);
    assert_eq!(
        points[0].value,
        telemetry::PointValue::Gauge(telemetry::Number::Int(2))
    );
}

#[test]
fn all_set_aside_batch_is_refused_when_disk_is_full() {
    const TEST: &str = "metrics_set_aside_full";
    let server = Server::start(TEST).restart_with_cap(TEST, 1);
    let kept = export_metrics(vec![resource_metrics(
        "timonier",
        vec![gauge_metric("m", now_nanos(), 1)],
    )]);
    assert_disk_full(&server.post_metrics(&kept));

    let only_set_aside = export_metrics(vec![resource_metrics("timonier", set_aside_metrics(2))]);
    assert_disk_full(&server.post_metrics(&only_set_aside));
    assert!(server.stored_points().is_empty());
}

#[test]
fn expired_metrics_day_files_are_deleted_at_startup() {
    const TEST: &str = "metrics_retention_startup";
    let server = Server::start(TEST);
    assert_eq!(
        server.post_metrics(&timonier_metrics(now_nanos())).status,
        200
    );
    let data = server.data_dir.clone();
    let today = server.day_files("metrics").remove(0);
    for file in ["1970-01-01.sqlite", "1970-01-01.sqlite-wal"] {
        fs::write(data.join("metrics").join(file), b"x").unwrap();
    }

    let server = server.restart(TEST);

    for gone in ["1970-01-01.sqlite", "1970-01-01.sqlite-wal"] {
        assert!(!data.join("metrics").join(gone).exists(), "{gone}");
    }
    assert!(data.join("metrics").join(today).exists());
    assert_eq!(server.stored_points().len(), 4);
}

fn span(trace: u8, id: u8, parent: u8, start: u64) -> Span {
    Span {
        trace_id: vec![trace; 16],
        span_id: vec![id; 8],
        parent_span_id: if parent == 0 {
            Vec::new()
        } else {
            vec![parent; 8]
        },
        name: format!("span {id}"),
        start_time_unix_nano: start,
        end_time_unix_nano: start + 10,
        ..Default::default()
    }
}

fn resource_spans(service: &str, spans: Vec<Span>) -> ResourceSpans {
    ResourceSpans {
        resource: Some(Resource {
            attributes: vec![KeyValue {
                key: "service.name".into(),
                value: string(service),
            }],
        }),
        scope_spans: vec![ScopeSpans {
            scope: Some(InstrumentationScope {
                name: "timonier::http".into(),
                version: "1.0".into(),
            }),
            spans,
        }],
    }
}

fn export_traces(resource_spans: Vec<ResourceSpans>) -> Vec<u8> {
    ExportTraceServiceRequest { resource_spans }.encode_to_vec()
}

fn log_partial_success(response: &Response) -> (i64, String) {
    assert_eq!(response.status, 200);
    assert_eq!(
        response.header("content-type"),
        Some("application/x-protobuf")
    );
    let reply = ExportLogsServiceResponse::decode(response.body.as_slice()).unwrap();
    let partial = reply.partial_success.unwrap();
    (partial.rejected_log_records, partial.error_message)
}

fn trace_partial_success(response: &Response) -> (i64, String) {
    assert_eq!(response.status, 200);
    assert_eq!(
        response.header("content-type"),
        Some("application/x-protobuf")
    );
    let reply = ExportTraceServiceResponse::decode(response.body.as_slice()).unwrap();
    let partial = reply.partial_success.unwrap();
    (partial.rejected_spans, partial.error_message)
}

#[test]
fn out_of_window_spans_are_set_aside_and_the_rest_stored() {
    let server = Server::start("out_of_window_spans");
    let now = now_nanos();
    let body = export_traces(vec![resource_spans(
        "timonier",
        vec![
            span(1, 1, 0, now),
            span(1, 2, 0, 1_000_000_000),
            span(1, 3, 0, now + 2 * HOUR),
        ],
    )]);
    assert_eq!(trace_partial_success(&server.post_traces(&body)).0, 2);
    let stored = server.stored_spans(&[1; 16]);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].span_id, [1; 8]);
}

fn one_span_batch(trace: u8, id: u8, start: u64) -> Vec<u8> {
    export_traces(vec![resource_spans(
        "timonier",
        vec![span(trace, id, 0, start)],
    )])
}

#[test]
fn timonier_trace_is_stored_whole() {
    let server = Server::start("traces_stored");
    let now = now_nanos();
    let attr = |key: &str, value: &str| KeyValue {
        key: key.into(),
        value: string(value),
    };
    let root = Span {
        kind: 2,
        trace_state: "vendor=1".into(),
        flags: 257,
        attributes: vec![
            attr("client.address", "10.0.0.7"),
            attr("http.route", "/health"),
        ],
        status: Some(SpanStatus {
            message: "upstream failed".into(),
            code: 2,
        }),
        ..span(1, 1, 0, now)
    };
    let child = Span {
        kind: 3,
        attributes: vec![attr("peer.service", "db")],
        events: vec![SpanEvent {
            time_unix_nano: now + 1002,
            name: "retry".into(),
            attributes: vec![attr("attempt", "2")],
        }],
        links: vec![SpanLink {
            trace_id: vec![9; 16],
            span_id: vec![8; 8],
            trace_state: "l=1".into(),
            attributes: vec![attr("why", "batch")],
            flags: 513,
        }],
        ..span(1, 2, 1, now + 1000)
    };
    let body = export_traces(vec![resource_spans("timonier", vec![root, child])]);
    let response = server.post_traces(&body);
    assert_eq!(response.status, 200);
    assert!(response.body.is_empty());

    let spans = server.stored_spans(&[1; 16]);
    assert_eq!(spans.len(), 2);
    let text = |key: &str, value: &str| telemetry::KeyValue {
        key: key.into(),
        value: Some(telemetry::AnyValue::String(value.into())),
    };
    let root = &spans[0];
    assert_eq!(root.span_id, vec![1; 8]);
    assert!(root.parent_span_id.is_empty());
    assert_eq!((root.name.as_str(), root.kind), ("span 1", 2));
    assert_eq!((root.trace_state.as_str(), root.flags), ("vendor=1", 257));
    assert_eq!(
        (root.start_time_unix_nano, root.end_time_unix_nano),
        (now, now + 10)
    );
    assert_eq!(
        root.attributes,
        [
            text("client.address", "10.0.0.7"),
            text("http.route", "/health")
        ]
    );
    assert_eq!(
        (root.status_code, root.status_message.as_str()),
        (2, "upstream failed")
    );
    assert_eq!(
        root.resource_attributes[0],
        text("service.name", "timonier")
    );
    assert_eq!(
        (&*root.scope_name, &*root.scope_version),
        ("timonier::http", "1.0")
    );

    let child = &spans[1];
    assert_eq!(child.span_id, vec![2; 8]);
    assert_eq!(child.parent_span_id, vec![1; 8]);
    assert_eq!(child.kind, 3);
    assert_eq!(child.attributes, [text("peer.service", "db")]);
    assert_eq!(
        child.events,
        [telemetry::SpanEvent {
            time_unix_nano: now + 1002,
            name: "retry".into(),
            attributes: vec![text("attempt", "2")],
        }]
    );
    assert_eq!(
        child.links,
        [telemetry::SpanLink {
            trace_id: vec![9; 16],
            span_id: vec![8; 8],
            trace_state: "l=1".into(),
            attributes: vec![text("why", "batch")],
            flags: 513,
        }]
    );
    assert_eq!(child.status_code, 0);
    assert!(child.status_message.is_empty());
}

#[test]
fn trace_crossing_midnight_is_read_back_whole() {
    let server = Server::start("traces_midnight");
    let midnight = now_nanos() / DAY * DAY;
    let body = export_traces(vec![resource_spans(
        "timonier",
        vec![span(1, 1, 0, midnight), span(1, 2, 1, midnight - 1)],
    )]);
    assert_eq!(server.post_traces(&body).status, 200);
    assert_eq!(server.day_files("traces").len(), 2);

    let spans = server.stored_spans(&[1; 16]);
    let starts: Vec<_> = spans.iter().map(|s| s.start_time_unix_nano).collect();
    assert_eq!(starts, [midnight - 1, midnight]);
}

#[test]
fn gzip_traces_are_accepted_and_stored() {
    let server = Server::start("traces_gzip");
    let body = gzip(&one_span_batch(1, 1, now_nanos()));
    let response = server.post_to(
        "/v1/traces",
        &[AUTH, PROTO, ("content-encoding", "gzip")],
        &body,
    );
    assert_eq!(response.status, 200);
    assert_eq!(server.stored_spans(&[1; 16]).len(), 1);
}

#[test]
fn traces_need_a_valid_token() {
    let server = Server::start("traces_unauthorized");
    let body = one_span_batch(1, 1, now_nanos());
    for headers in [vec![("authorization", "Bearer nope"), PROTO], vec![PROTO]] {
        let response = server.post_to("/v1/traces", &headers, &body);
        assert_eq!(response.status, 401);
        assert_eq!(response.header("www-authenticate"), Some("Bearer"));
    }
    assert!(server.day_files("traces").is_empty());
    assert_eq!(server.post_traces(&body).status, 200);
}

#[test]
fn too_many_spans_are_refused() {
    let server = Server::start("traces_many_spans");
    let spans = vec![Span::default(); MAX_SPANS + 1];
    let response = server.post_traces(&export_traces(vec![resource_spans("timonier", spans)]));
    assert_eq!(response.status, 413);
    assert_eq!(response.status_message().code, 8);
    let valid = one_span_batch(1, 1, now_nanos());
    assert_eq!(server.post_traces(&valid).status, 200);
}

#[test]
fn spans_with_invalid_ids_are_set_aside() {
    let server = Server::start("traces_set_aside");
    let now = now_nanos();
    let no_trace = Span {
        trace_id: Vec::new(),
        ..span(1, 2, 0, now)
    };
    let zero_span = Span {
        span_id: vec![0; 8],
        ..span(1, 3, 0, now)
    };
    let body = export_traces(vec![resource_spans(
        "timonier",
        vec![span(1, 1, 0, now), no_trace, zero_span],
    )]);
    let (rejected, message) = trace_partial_success(&server.post_traces(&body));
    assert_eq!(rejected, 2);
    assert!(!message.is_empty());

    let spans = server.stored_spans(&[1; 16]);
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].span_id, vec![1; 8]);
}

#[test]
fn disk_above_cap_covers_traces() {
    const TEST: &str = "traces_disk_cap";
    let server = Server::start(TEST);
    let now = now_nanos();
    let old = one_span_batch(1, 1, now - 3 * DAY);
    assert_eq!(server.post_traces(&old).status, 200);
    assert_eq!(server.post_traces(&one_span_batch(2, 1, now)).status, 200);
    let both = server.day_files("traces");
    assert_eq!(both.len(), 2);

    // A cap of 1 relies on the host disk being more than 1% used.
    let server = server.restart_with_cap(TEST, 1);
    assert_eq!(server.day_files("traces"), [both[1].clone()]);

    assert_disk_full(&server.post_traces(&one_span_batch(3, 1, now)));

    assert_eq!(server.stored_spans(&[2; 16]).len(), 1);
}

#[test]
fn all_invalid_span_batch_is_refused_when_disk_is_full() {
    const TEST: &str = "traces_set_aside_full";
    let server = Server::start(TEST).restart_with_cap(TEST, 1);
    assert_disk_full(&server.post_traces(&one_span_batch(1, 1, now_nanos())));

    let invalid = Span {
        trace_id: Vec::new(),
        ..span(1, 1, 0, now_nanos())
    };
    let body = export_traces(vec![resource_spans("timonier", vec![invalid])]);
    assert_disk_full(&server.post_traces(&body));
    assert!(server.stored_spans(&[1; 16]).is_empty());
}

#[test]
fn expired_traces_day_files_are_deleted_at_startup() {
    const TEST: &str = "traces_retention_startup";
    let server = Server::start(TEST);
    let first = one_span_batch(1, 1, now_nanos());
    assert_eq!(server.post_traces(&first).status, 200);
    let data = server.data_dir.clone();
    let today = server.day_files("traces").remove(0);
    for file in ["1970-01-01.sqlite", "1970-01-01.sqlite-wal"] {
        fs::write(data.join("traces").join(file), b"x").unwrap();
    }

    let server = server.restart(TEST);

    for gone in ["1970-01-01.sqlite", "1970-01-01.sqlite-wal"] {
        assert!(!data.join("traces").join(gone).exists(), "{gone}");
    }
    assert!(data.join("traces").join(today).exists());
    assert_eq!(server.stored_spans(&[1; 16]).len(), 1);
}

#[cfg(feature = "fault-injection")]
#[test]
fn failing_writes_stop_the_writer_process_and_keep_acknowledged_data() {
    let mut server = Server::start("failing_writes");
    let kept = unique_id();
    assert_eq!(server.post_valid(&timonier_batch(&[&kept])).status, 200);
    for _ in 0..5 {
        let body = fault_batch(tinyobserve_telemetry_sqlite::FAIL_WRITE);
        assert_eq!(server.post_valid(&body).status, 503);
    }
    let last = post_raw(
        &server,
        &fault_batch(tinyobserve_telemetry_sqlite::FAIL_WRITE),
    );
    assert!(!last.starts_with(b"HTTP/1.1 200"));

    assert_eq!(wait_for_exit(&mut server), 1);
    let log = exit_log(&mut server);
    assert!(log.contains("storage writer stopped: 6 consecutive write failures"));
    assert!(log.contains("error: storage writer stopped"));

    let relaunched = Server::launch("failing_writes", LONG_TIMEOUT_SECS, TEST_DISK_CAP_PERCENT);
    assert_eq!(correlation_ids(&relaunched.stored()), [kept]);
}

#[cfg(feature = "fault-injection")]
#[test]
fn panicking_writer_stops_the_process() {
    let mut server = Server::start("panicking_writer");
    let kept = unique_id();
    assert_eq!(server.post_valid(&timonier_batch(&[&kept])).status, 200);
    let raw = post_raw(
        &server,
        &fault_batch(tinyobserve_telemetry_sqlite::PANIC_WRITER),
    );
    assert!(!raw.starts_with(b"HTTP/1.1 200"));

    assert_eq!(wait_for_exit(&mut server), 1);
    assert!(exit_log(&mut server).contains("error: storage writer stopped"));

    let relaunched = Server::launch("panicking_writer", LONG_TIMEOUT_SECS, TEST_DISK_CAP_PERCENT);
    assert_eq!(correlation_ids(&relaunched.stored()), [kept]);
}

#[cfg(feature = "fault-injection")]
#[test]
fn panicking_retention_task_stops_the_process() {
    let mut server = Server::launch_with_env(
        "panicking_retention_task",
        LONG_TIMEOUT_SECS,
        TEST_DISK_CAP_PERCENT,
        &[FAST_TICKS, ("TINYOBSERVE_FAULT_PANIC_TASK", "retention")],
    );

    assert_eq!(wait_for_exit(&mut server), 1);
    assert!(exit_log(&mut server).contains("error: retention task stopped"));
}

#[cfg(feature = "fault-injection")]
#[test]
fn panicking_disk_cap_task_stops_the_process() {
    let mut server = Server::launch_with_env(
        "panicking_disk_cap_task",
        LONG_TIMEOUT_SECS,
        TEST_DISK_CAP_PERCENT,
        &[FAST_TICKS, ("TINYOBSERVE_FAULT_PANIC_TASK", "disk-cap")],
    );

    assert_eq!(wait_for_exit(&mut server), 1);
    assert!(exit_log(&mut server).contains("error: disk cap task stopped"));
}

#[cfg(feature = "fault-injection")]
#[test]
fn expired_day_files_are_deleted_by_the_periodic_retention() {
    const TEST: &str = "periodic_retention";
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(TEST);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("data")).unwrap();
    fs::write(
        dir.join("data")
            .join(tinyobserve_telemetry_sqlite::FAKE_DISK_USAGE),
        "1 99",
    )
    .unwrap();
    let server = Server::launch_with_env(
        TEST,
        LONG_TIMEOUT_SECS,
        TEST_DISK_CAP_PERCENT,
        &[FAST_TICKS],
    );
    server.expect_ok();
    let logs = server.data_dir.join("logs");
    let today = server.day_files("logs").pop().unwrap();
    let expired = logs.join("1970-01-01.sqlite");
    let expired_wal = logs.join("1970-01-01.sqlite-wal");
    fs::write(&expired, b"").unwrap();
    fs::write(&expired_wal, b"").unwrap();

    eventually(|| (!expired.exists() && !expired_wal.exists()).then_some(()));
    assert!(logs.join(today).exists());
    server.expect_ok();
}

#[cfg(feature = "fault-injection")]
#[test]
fn ingest_resumes_when_disk_space_is_freed() {
    const TEST: &str = "disk_space_freed";
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(TEST);
    let _ = fs::remove_dir_all(&dir);
    let data = dir.join("data");
    fs::create_dir_all(&data).unwrap();
    let fake = data.join(tinyobserve_telemetry_sqlite::FAKE_DISK_USAGE);
    fs::write(&fake, "99 1").unwrap();
    let server = Server::launch_with_env(TEST, LONG_TIMEOUT_SECS, 80, &[FAST_TICKS]);

    let id = unique_id();
    assert_disk_full(&server.post_valid(&timonier_batch(&[&id])));

    let staged = data.join("staged");
    fs::write(&staged, "1 99").unwrap();
    fs::rename(&staged, &fake).unwrap();
    eventually(|| (server.post_valid(&timonier_batch(&[&id])).status == 200).then_some(()));
    assert_eq!(correlation_ids(&server.stored()), [id]);
}

/// Points read from the day files while the server keeps running.
#[cfg(feature = "fault-injection")]
fn live_points(server: &Server) -> Vec<telemetry::Point> {
    SqliteStore::open(&server.data_dir)
        .and_then(|store| store.scan_metrics(0..i64::MAX as u64 + 1))
        .unwrap_or_default()
}

/// The highest stored value of each own metric, keyed by name and `reason` label.
#[cfg(feature = "fault-injection")]
fn self_metric_maxima(
    points: &[telemetry::Point],
) -> std::collections::BTreeMap<(String, String), i64> {
    let mut maxima = std::collections::BTreeMap::new();
    for point in points
        .iter()
        .filter(|p| p.name.starts_with("tinyobserve.ingest."))
    {
        let telemetry::PointValue::Sum {
            value: telemetry::Number::Int(value),
            monotonic: true,
            temporality: telemetry::Temporality::Cumulative,
        } = point.value
        else {
            panic!("unexpected self-metric value {:?}", point.value);
        };
        assert_eq!(
            service_of(point),
            &telemetry::AnyValue::String("tinyobserve".into())
        );
        let Some(telemetry::AnyValue::String(reason)) = point.attributes[0].value.clone() else {
            panic!("missing reason label");
        };
        let slot = maxima
            .entry((point.name.to_string(), reason))
            .or_insert(value);
        *slot = (*slot).max(value);
    }
    maxima
}

#[cfg(feature = "fault-injection")]
fn launch_fast(test: &str) -> Server {
    let _ = fs::remove_dir_all(PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(test));
    Server::launch_with_env(
        test,
        LONG_TIMEOUT_SECS,
        TEST_DISK_CAP_PERCENT,
        &[FAST_TICKS],
    )
}

#[cfg(feature = "fault-injection")]
const SELF_METRIC_PAIRS: [(&str, &str); 6] = [
    ("tinyobserve.ingest.refused", "disk_full"),
    ("tinyobserve.ingest.refused", "storage_unavailable"),
    ("tinyobserve.ingest.refused", "write_failed"),
    ("tinyobserve.ingest.set_aside", "unsupported_point_kind"),
    ("tinyobserve.ingest.set_aside", "invalid_span_id"),
    ("tinyobserve.ingest.set_aside", "out_of_window"),
];

#[cfg(feature = "fault-injection")]
#[test]
fn self_metrics_exist_at_zero_when_nothing_happened() {
    let server = launch_fast("self_metrics_zero");
    // Two full flushes written, so any self-counting would already show.
    let points = eventually(|| {
        let points = live_points(&server);
        let ingest = points
            .iter()
            .filter(|p| p.name.starts_with("tinyobserve.ingest."))
            .count();
        (ingest >= 2 * SELF_METRIC_PAIRS.len()).then_some(points)
    });
    let maxima = self_metric_maxima(&points);
    assert_eq!(maxima.len(), SELF_METRIC_PAIRS.len());
    for (name, reason) in SELF_METRIC_PAIRS {
        assert_eq!(maxima[&(name.to_owned(), reason.to_owned())], 0, "{reason}");
    }
}

#[cfg(feature = "fault-injection")]
#[test]
fn set_aside_and_refused_batches_are_counted_under_tinyobserve() {
    let server = launch_fast("self_metrics_counts");
    let now = now_nanos();

    let mut set_aside = set_aside_metrics(2);
    set_aside.push(summary_metric(SUMMARY_NAME, 3));
    let metrics = export_metrics(vec![resource_metrics("timonier", set_aside)]);
    assert_eq!(partial_success(&server.post_metrics(&metrics)).0, 2);

    let no_trace = Span {
        trace_id: Vec::new(),
        ..span(1, 2, 0, now)
    };
    let zero_span = Span {
        span_id: vec![0; 8],
        ..span(1, 3, 0, now)
    };
    let traces = export_traces(vec![resource_spans(
        "timonier",
        vec![span(1, 1, 0, now), no_trace, zero_span],
    )]);
    assert_eq!(trace_partial_success(&server.post_traces(&traces)).0, 2);

    for _ in 0..2 {
        let body = fault_batch(tinyobserve_telemetry_sqlite::FAIL_WRITE);
        assert_eq!(server.post_valid(&body).status, 503);
    }
    let out_of_window = export(vec![
        timonier_record(0, &unique_id(), u64::MAX, 0),
        timonier_record(1, &unique_id(), 1_000_000_000, 0),
    ]);
    assert_eq!(log_partial_success(&server.post_valid(&out_of_window)).0, 2);

    let wanted = [
        ("tinyobserve.ingest.set_aside", "unsupported_point_kind", 2),
        ("tinyobserve.ingest.set_aside", "invalid_span_id", 2),
        ("tinyobserve.ingest.refused", "write_failed", 2),
        ("tinyobserve.ingest.set_aside", "out_of_window", 2),
        ("tinyobserve.ingest.refused", "disk_full", 0),
        ("tinyobserve.ingest.refused", "storage_unavailable", 0),
    ];
    eventually(|| {
        let maxima = self_metric_maxima(&live_points(&server));
        wanted
            .iter()
            .all(|(name, reason, value)| {
                maxima.get(&((*name).to_owned(), (*reason).to_owned())) == Some(value)
            })
            .then_some(())
    });
}

/// On-disk integration test: the harness has no query API, so it reads the sqlite files.
#[cfg(feature = "fault-injection")]
#[test]
fn disk_use_and_stored_size_are_recorded_under_tinyobserve() {
    const TEST: &str = "self_metrics_disk_size";
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(TEST);
    let _ = fs::remove_dir_all(&dir);
    let data = dir.join("data");
    fs::create_dir_all(&data).unwrap();
    fs::write(
        data.join(tinyobserve_telemetry_sqlite::FAKE_DISK_USAGE),
        "30 70",
    )
    .unwrap();
    let server = Server::launch_with_env(TEST, LONG_TIMEOUT_SECS, 80, &[FAST_TICKS]);
    assert_eq!(
        server.post_valid(&timonier_batch(&[&unique_id()])).status,
        200
    );

    eventually(|| {
        let points = live_points(&server);
        let size_of = |signal: &str| {
            points
                .iter()
                .filter(|p| &*p.name == "tinyobserve.storage.size")
                .filter(|p| {
                    p.attributes[0].value == Some(telemetry::AnyValue::String(signal.into()))
                })
                .filter_map(|p| match p.value {
                    telemetry::PointValue::Gauge(telemetry::Number::Int(v)) => Some(v),
                    _ => None,
                })
                .max()
        };
        let disk = points
            .iter()
            .find(|p| &*p.name == "tinyobserve.disk.used")?;
        assert_eq!(
            disk.value,
            telemetry::PointValue::Gauge(telemetry::Number::Double(30.0))
        );
        assert_eq!(&*disk.unit, "%");
        assert_eq!(disk.start_time_unix_nano, 0);
        assert_eq!(
            service_of(disk),
            &telemetry::AnyValue::String("tinyobserve".into())
        );
        size_of("traces")?;
        (size_of("logs")? > 0 && size_of("metrics")? > 0).then_some(())
    });
}

#[cfg(feature = "fault-injection")]
#[test]
fn disk_cap_keeps_the_newest_day_when_every_day_is_old() {
    const TEST: &str = "disk_cap_newest_day";
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(TEST);
    let _ = fs::remove_dir_all(&dir);
    let data = dir.join("data");
    fs::create_dir_all(data.join("logs")).unwrap();
    for day in ["1970-01-01.sqlite", "1970-01-02.sqlite"] {
        fs::write(data.join("logs").join(day), "").unwrap();
    }
    fs::write(
        data.join(tinyobserve_telemetry_sqlite::FAKE_DISK_USAGE),
        "99 1",
    )
    .unwrap();
    let server = Server::launch_with_env(TEST, LONG_TIMEOUT_SECS, 80, &[FAST_TICKS]);

    assert_eq!(server.day_files("logs"), ["1970-01-02.sqlite"]);
    assert_disk_full(&server.post_valid(&timonier_batch(&[&unique_id()])));
    // Only a periodic full-disk tick deletes this older day, so its removal proves one ran.
    let older = data.join("logs").join("1970-01-01.sqlite");
    fs::write(&older, "").unwrap();
    eventually(|| (!older.exists()).then_some(()));
    assert_eq!(server.day_files("logs"), ["1970-01-02.sqlite"]);
}

#[test]
fn header_read_timeouts_are_not_logged_as_failures() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("header_timeout_log");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let config = dir.join("config.toml");
    fs::write(
        &config,
        format!(
            "[ingest]\nlisten = \"127.0.0.1:0\"\ntokens = [\"secret\"]\nread_timeout_secs = 1\n\n[api]\nlisten = \"127.0.0.1:0\"\ntokens = [\"reader\"]\nread_timeout_secs = 1\n\n[storage]\ndata_dir = {:?}\n\n[telemetry]\ndisk_cap_percent = {TEST_DISK_CAP_PERCENT}\n",
            dir.join("data").display().to_string()
        ),
    )
    .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_tinyobserve"));
    command.arg("--config").arg(&config);
    let (child, lines) = common::spawn(command);
    let mut child = common::KillOnDrop(child);
    let (ingest, api) = common::listening(&mut child, &lines, true);
    let addrs = [ingest, api.unwrap()];

    let idle: Vec<TcpStream> = addrs
        .iter()
        .map(|addr| TcpStream::connect(addr).unwrap())
        .collect();
    let keep_alive: Vec<TcpStream> = addrs
        .iter()
        .map(|addr| {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .write_all(b"GET /v1/logs HTTP/1.1\r\nhost: tinyobserve\r\n\r\n")
                .unwrap();
            stream
        })
        .collect();
    for stream in idle {
        assert_closed_by_server(stream);
    }
    for mut stream in keep_alive {
        stream.set_read_timeout(Some(common::TIMEOUT)).unwrap();
        let mut raw = Vec::new();
        let _ = stream.read_to_end(&mut raw);
        assert!(raw.starts_with(b"HTTP/1.1 "));
    }

    for addr in addrs {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(b"\0\r\n\r\n").unwrap();
    }
    let mut failures = Vec::new();
    common::wait_for(&lines, common::TIMEOUT, |line| {
        if line.starts_with("connection failed:") {
            failures.push(line.to_string());
        }
        (failures.len() == 2).then_some(())
    })
    .expect("parse errors are still logged");
    for line in failures {
        assert!(!line.contains("timeout"), "{line}");
    }
}
