use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use prost::Message;
use serde_json::{Value, json};
use tinyobserve_telemetry_otlp::any_value::Value as Wire;
use tinyobserve_telemetry_otlp::{
    AnyValue, ExportLogsServiceRequest, ExportMetricsServiceRequest, ExportTraceServiceRequest,
    Gauge, Histogram, HistogramDataPoint, InstrumentationScope, KeyValue, LogRecord, Metric,
    NumberDataPoint, Resource, ResourceLogs, ResourceMetrics, ResourceSpans, ScopeLogs,
    ScopeMetrics, ScopeSpans, Span, SpanStatus, Sum, Summary, SummaryDataPoint, ValueAtQuantile,
    metric, number_data_point,
};

mod common;

const DAY: u64 = 86_400_000_000_000;
const INGEST_AUTH: (&str, &str) = ("authorization", "Bearer secret");
const READER_AUTH: (&str, &str) = ("authorization", "Bearer reader");

struct Server {
    child: common::KillOnDrop,
    ingest: SocketAddr,
    api: SocketAddr,
    // Last, so the folder is removed only after the process has stopped.
    _dir: common::Tree,
}

impl Server {
    fn start(test: &str) -> Self {
        Self::launch(common::tmp(test))
    }

    fn restart(self) -> Self {
        let Self {
            mut child,
            _dir: dir,
            ..
        } = self;
        let _ = child.kill();
        let _ = child.wait();
        Self::launch(dir)
    }

    fn launch(dir: common::Tree) -> Self {
        let config = dir.join("config.toml");
        fs::write(
            &config,
            format!(
                "[ingest]\nlisten = \"127.0.0.1:0\"\ntokens = [\"secret\"]\n\n[api]\nlisten = \"127.0.0.1:0\"\ntokens = [\"reader\"]\n\n[storage]\ndata_dir = {:?}\n\n[telemetry]\ndisk_cap_percent = 99\n",
                dir.join("data").display().to_string()
            ),
        )
        .unwrap();

        let mut command = Command::new(env!("CARGO_BIN_EXE_tinyobserve"));
        command.arg("--config").arg(&config);
        let (mut child, lines) = common::spawn(command);
        let (ingest, api) = common::listening(&mut child, &lines, true);
        Self {
            child,
            ingest,
            api: api.unwrap(),
            _dir: dir,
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

    fn mcp_with(&self, headers: &[(&str, &str)], body: &str) -> Response {
        let length = body.len().to_string();
        let mut headers = headers.to_vec();
        headers.push(("content-type", "application/json"));
        headers.push(("content-length", &length));
        exchange(self.api, "/mcp", &headers, body.as_bytes())
    }

    fn search(&self, body: Value) -> Response {
        let response = self.search_with(&[READER_AUTH], &body);
        assert_eq!(response.status, 200, "{}", response.text());
        response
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
fn oversized_messages_page_under_the_response_cap() {
    let server = Server::start("search_response_cap");
    let now = now_nanos();
    let big = "\u{1}".repeat(300_000);
    let records = (1..=6).map(|i| record(now - i * 1000, 9, &big, 200));
    server.ingest("svc", records.collect());

    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    let mut cut = false;
    for _ in 0..10 {
        let mut body = with(range(now), json!({"limit": 10}));
        if let Some(cursor) = &cursor {
            body["cursor"] = json!(cursor);
        }
        let response = server.search(body);
        assert!(response.body.len() <= tinyobserve_telemetry_api::MAX_RESPONSE_BYTES);
        let logs = response.logs();
        seen.extend(times(&logs));
        cursor = response.next_cursor();
        cut |= logs.len() < 10 && cursor.is_some();
        if cursor.is_none() {
            break;
        }
    }
    assert!(cut, "no response was cut by the cap");
    let expected: Vec<u64> = (1..=6).map(|i| now - i * 1000).collect();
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
fn a_double_filter_matches_its_exact_value() {
    let server = Server::start("search_exact_double");
    let now = now_nanos();
    let ratio = LogRecord {
        attributes: vec![attr(
            "ratio",
            Some(AnyValue {
                value: Some(Wire::DoubleValue(906.7979265841685)),
            }),
        )],
        ..record(now, 9, "ratio", 200)
    };
    server.ingest("svc", vec![ratio]);
    let count = |extra: Value| server.search(with(range(now), extra)).logs().len();

    // Without float_roundtrip serde_json parses this literal as its neighbour, ...684.
    assert_eq!(
        count(json!({"attributes": {"ratio": 906.7979265841685}})),
        1
    );
    assert_eq!(
        count(json!({"attributes": {"ratio": 906.7979265841684}})),
        0
    );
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
    // Odd, so an f64 cannot hold it; recent, so ingest keeps it.
    let time = (now_nanos() - 1_000_000_000) | 1;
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
        assert_eq!(logs[0]["time_unix_nano"], time.to_string());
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

const SEC: u64 = 1_000_000_000;
const CUMULATIVE: i32 = 2;

impl Server {
    fn ingest_metrics(&self, service: &str, metrics: Vec<Metric>) {
        let body = ExportMetricsServiceRequest {
            resource_metrics: vec![ResourceMetrics {
                resource: Some(Resource {
                    attributes: vec![attr("service.name", string(service))],
                }),
                scope_metrics: vec![ScopeMetrics {
                    scope: None,
                    metrics,
                }],
            }],
        }
        .encode_to_vec();
        let length = body.len().to_string();
        let response = exchange(
            self.ingest,
            "/v1/metrics",
            &[
                INGEST_AUTH,
                ("content-type", "application/x-protobuf"),
                ("content-length", &length),
            ],
            &body,
        );
        assert_eq!(response.status, 200);
    }

    fn api_post(&self, path: &str, headers: &[(&str, &str)], body: &Value) -> Response {
        let body = body.to_string();
        let length = body.len().to_string();
        let mut headers = headers.to_vec();
        headers.push(("content-type", "application/json"));
        headers.push(("content-length", &length));
        exchange(self.api, path, &headers, body.as_bytes())
    }

    fn metric_query(&self, body: Value) -> Value {
        let response = self.api_post("/api/metrics/query", &[READER_AUTH], &body);
        assert_eq!(response.status, 200, "{}", response.text());
        serde_json::from_slice(&response.body).unwrap()
    }

    fn metric_names(&self, start: u64, end: u64) -> Vec<(String, String, String, u64)> {
        let body = json!({
            "start_unix_nano": start.to_string(),
            "end_unix_nano": end.to_string(),
        });
        let response = self.api_post("/api/metrics/names", &[READER_AUTH], &body);
        assert_eq!(response.status, 200, "{}", response.text());
        let json: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(json["truncated"], false);
        json["metrics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                let field = |key: &str| m[key].as_str().unwrap().to_owned();
                (
                    field("name"),
                    field("kind"),
                    field("unit"),
                    m["series"].as_u64().unwrap(),
                )
            })
            .collect()
    }

    fn metric_tags(&self, name: &str, start: u64, end: u64) -> Value {
        let body = json!({
            "name": name,
            "start_unix_nano": start.to_string(),
            "end_unix_nano": end.to_string(),
        });
        let response = self.api_post("/api/metrics/tags", &[READER_AUTH], &body);
        assert_eq!(response.status, 200, "{}", response.text());
        serde_json::from_slice(&response.body).unwrap()
    }
}

/// Midnight UTC of the day before today, so every test point is in the past.
fn yesterday() -> u64 {
    now_nanos() / DAY * DAY - DAY
}

fn route(value: &str) -> Vec<KeyValue> {
    vec![attr("http.route", string(value))]
}

fn number(time: u64, start: u64, value: i64, attributes: Vec<KeyValue>) -> NumberDataPoint {
    NumberDataPoint {
        start_time_unix_nano: start,
        time_unix_nano: time,
        value: Some(number_data_point::Value::AsInt(value)),
        attributes,
        ..Default::default()
    }
}

fn gauge_of(name: &str, points: Vec<NumberDataPoint>) -> Metric {
    Metric {
        name: name.into(),
        unit: "1".into(),
        data: Some(metric::Data::Gauge(Gauge {
            data_points: points,
        })),
    }
}

fn sum_of(name: &str, monotonic: bool, points: Vec<NumberDataPoint>) -> Metric {
    Metric {
        name: name.into(),
        unit: "1".into(),
        data: Some(metric::Data::Sum(Sum {
            data_points: points,
            aggregation_temporality: CUMULATIVE,
            is_monotonic: monotonic,
        })),
    }
}

fn histogram_point(time: u64, start: u64, counts: [u64; 4], path: &str) -> HistogramDataPoint {
    HistogramDataPoint {
        start_time_unix_nano: start,
        time_unix_nano: time,
        count: counts.iter().sum(),
        bucket_counts: counts.to_vec(),
        explicit_bounds: vec![0.1, 0.5, 1.0],
        attributes: route(path),
        ..Default::default()
    }
}

fn histogram_of(name: &str, points: Vec<HistogramDataPoint>) -> Metric {
    Metric {
        name: name.into(),
        unit: "s".into(),
        data: Some(metric::Data::Histogram(Histogram {
            data_points: points,
            aggregation_temporality: CUMULATIVE,
        })),
    }
}

fn summary_point(
    time: u64,
    start: u64,
    count: u64,
    sum: f64,
    quantiles: &[(f64, f64)],
) -> SummaryDataPoint {
    SummaryDataPoint {
        start_time_unix_nano: start,
        time_unix_nano: time,
        count,
        sum,
        quantile_values: quantiles
            .iter()
            .map(|&(quantile, value)| ValueAtQuantile { quantile, value })
            .collect(),
        ..Default::default()
    }
}

fn summary_of(name: &str, points: Vec<SummaryDataPoint>) -> Metric {
    Metric {
        name: name.into(),
        unit: "s".into(),
        data: Some(metric::Data::Summary(Summary {
            data_points: points,
        })),
    }
}

fn query_body(name: &str, start: u64, end: u64, step: u64, aggregation: impl Into<Value>) -> Value {
    json!({
        "name": name,
        "start_unix_nano": start.to_string(),
        "end_unix_nano": end.to_string(),
        "step_nanos": step.to_string(),
        "aggregation": aggregation.into(),
    })
}

fn values(group: &Value) -> Vec<Option<f64>> {
    group["values"]
        .as_array()
        .unwrap()
        .iter()
        .map(Value::as_f64)
        .collect()
}

fn single_group(result: &Value) -> Vec<Option<f64>> {
    assert_eq!(result["groups"].as_array().unwrap().len(), 1, "{result}");
    values(&result["groups"][0])
}

fn assert_values(actual: &[Option<f64>], expected: &[Option<f64>]) {
    assert_eq!(actual.len(), expected.len(), "{actual:?} vs {expected:?}");
    for (actual, expected) in actual.iter().zip(expected) {
        match (actual, expected) {
            (Some(a), Some(e)) => assert!((a - e).abs() < 1e-9, "{actual:?} vs {expected:?}"),
            (None, None) => {}
            _ => panic!("{actual:?} vs {expected:?}"),
        }
    }
}

#[test]
fn p95_latency_per_route_for_one_service() {
    let server = Server::start("metrics_p95_routes");
    let base = yesterday();
    let latency = "http.server.request.duration";
    let at = |seconds: u64| base + seconds * SEC;
    server.ingest_metrics(
        "timonier",
        vec![histogram_of(
            latency,
            vec![
                histogram_point(at(30), base, [0, 0, 0, 0], "/a"),
                histogram_point(at(90), base, [10, 80, 10, 0], "/a"),
                histogram_point(at(150), base, [10, 80, 10, 10], "/a"),
                histogram_point(at(30), base, [0, 0, 0, 0], "/b"),
                histogram_point(at(90), base, [100, 0, 0, 0], "/b"),
                histogram_point(at(150), base, [100, 50, 0, 0], "/b"),
            ],
        )],
    );
    server.ingest_metrics(
        "other",
        vec![histogram_of(
            latency,
            vec![
                histogram_point(at(30), base, [0, 0, 0, 0], "/a"),
                histogram_point(at(90), base, [0, 0, 0, 1000], "/a"),
            ],
        )],
    );
    let mut body = query_body(latency, at(60), at(180), 60 * SEC, "p95");
    body["by"] = json!(["http.route"]);
    body["attributes"] = json!({"service.name": "timonier"});
    let result = server.metric_query(body);

    assert_eq!(
        result["timestamps_unix_nano"],
        json!([at(60).to_string(), at(120).to_string()])
    );
    let groups = result["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 2);
    for group in groups {
        let expected: &[Option<f64>] = match group["labels"]["http.route"].as_str().unwrap() {
            "/a" => &[Some(0.75), Some(1.0)],
            "/b" => &[Some(0.095), Some(0.48)],
            other => panic!("unexpected route {other}"),
        };
        assert_values(&values(group), expected);
    }

    // At 0.9 /a gives 0.1 + 0.4 * 80 / 80 = 0.5, then the top bound 1.0 (only +Inf holds points);
    // /b gives 0.1 * 90 / 100 = 0.09, then 0.1 + 0.4 * 45 / 50 = 0.46.
    for (quantile, a, b) in [
        (0.95, [Some(0.75), Some(1.0)], [Some(0.095), Some(0.48)]),
        (0.9, [Some(0.5), Some(1.0)], [Some(0.09), Some(0.46)]),
    ] {
        let mut body = query_body(
            latency,
            at(60),
            at(180),
            60 * SEC,
            json!({"quantile": quantile}),
        );
        body["by"] = json!(["http.route"]);
        body["attributes"] = json!({"service.name": "timonier"});
        let result = server.metric_query(body);
        let groups = result["groups"].as_array().unwrap();
        let mut routes: Vec<_> = groups
            .iter()
            .map(|g| g["labels"]["http.route"].as_str().unwrap())
            .collect();
        routes.sort_unstable();
        assert_eq!(routes, ["/a", "/b"], "{result}");
        for group in groups {
            let expected = if group["labels"]["http.route"] == "/a" {
                a
            } else {
                b
            };
            assert_values(&values(group), &expected);
        }
    }

    let mut body = query_body(
        latency,
        at(60),
        at(180),
        60 * SEC,
        json!({"quantile": 0.95}),
    );
    body["by"] = json!(["http.route"]);
    body["attributes"] = json!({"service.name": "timonier"});
    let (is_error, text) = server.mcp_call("query_metrics", &body);
    let rest = server.api_post("/api/metrics/query", &[READER_AUTH], &body);
    assert!(!is_error, "{text}");
    assert_eq!(text.as_bytes(), rest.body);
}

#[test]
fn summary_quantiles_return_stored_values_and_the_largest_per_step() {
    let server = Server::start("metrics_summary_quantiles");
    let base = yesterday();
    let at = |seconds: u64| base + seconds * SEC;
    let quantiles = |p50, p95, p99| [(0.5, p50), (0.95, p95), (0.99, p99)];
    server.ingest_metrics(
        "svc",
        vec![summary_of(
            "gc",
            vec![
                summary_point(at(30), base, 1, 1.0, &quantiles(50.0, 50.0, 50.0)),
                summary_point(at(70), base, 2, 2.0, &quantiles(1.0, 2.0, 3.0)),
                summary_point(at(100), base, 3, 3.0, &quantiles(4.0, 1.0, 9.0)),
                summary_point(at(130), base, 4, 4.0, &quantiles(7.0, 0.5, 0.25)),
            ],
        )],
    );
    for (aggregation, expected) in [
        ("p50", [Some(4.0), Some(7.0)]),
        ("p95", [Some(2.0), Some(0.5)]),
        ("p99", [Some(9.0), Some(0.25)]),
    ] {
        let result = server.metric_query(query_body("gc", at(60), at(180), 60 * SEC, aggregation));
        assert_values(&single_group(&result), &expected);
    }
    let any = json!({"quantile": 0.95});
    let result = server.metric_query(query_body("gc", at(60), at(180), 60 * SEC, any));
    assert_values(&single_group(&result), &[Some(2.0), Some(0.5)]);
}

#[test]
fn a_summary_without_the_asked_quantile_is_a_bad_request_listing_its_quantiles() {
    let server = Server::start("metrics_summary_missing_quantile");
    let base = yesterday();
    server.ingest_metrics(
        "svc",
        vec![summary_of(
            "gc",
            vec![summary_point(
                base + 70 * SEC,
                base,
                1,
                1.0,
                &[(0.5, 1.0), (0.99, 2.0)],
            )],
        )],
    );
    let body = query_body("gc", base + 60 * SEC, base + 120 * SEC, 60 * SEC, "p95");
    let response = server.api_post("/api/metrics/query", &[READER_AUTH], &body);
    assert_eq!(response.status, 400);
    let error: Value = serde_json::from_slice(&response.body).unwrap();
    let message = error["error"].as_str().unwrap();
    assert!(message.contains("0.5, 0.99"), "{message}");

    let any = json!({"quantile": 0.75});
    let body = query_body("gc", base + 60 * SEC, base + 120 * SEC, 60 * SEC, any);
    let response = server.api_post("/api/metrics/query", &[READER_AUTH], &body);
    assert_eq!(response.status, 400);
    let error: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(
        error["error"],
        "summary has no 0.75 quantile, it has 0.5, 0.99"
    );
    let (is_error, text) = server.mcp_call("query_metrics", &body);
    assert!(is_error);
    assert_eq!(text.as_bytes(), response.body);
}

#[test]
fn summaries_reject_max() {
    let server = Server::start("metrics_summary_max");
    let base = yesterday();
    server.ingest_metrics(
        "svc",
        vec![summary_of(
            "gc",
            vec![summary_point(base + 70 * SEC, base, 1, 1.0, &[])],
        )],
    );
    let body = query_body("gc", base + 60 * SEC, base + 120 * SEC, 60 * SEC, "max");
    let response = server.api_post("/api/metrics/query", &[READER_AUTH], &body);
    assert_eq!(response.status, 400);
}

#[test]
fn summary_avg_and_rate_come_from_the_counts_and_sums() {
    let server = Server::start("metrics_summary_avg_rate");
    let base = yesterday();
    let at = |seconds: u64| base + seconds * SEC;
    server.ingest_metrics(
        "svc",
        vec![summary_of(
            "gc",
            vec![
                summary_point(at(30), base, 100, 100.0, &[]),
                summary_point(at(90), base, 700, 700.0 + 300.0, &[]),
                summary_point(at(150), base, 1000, 1000.0 + 600.0, &[]),
            ],
        )],
    );
    let avg = server.metric_query(query_body("gc", at(60), at(180), 60 * SEC, "avg"));
    assert_values(&single_group(&avg), &[Some(1.5), Some(2.0)]);
    let rate = server.metric_query(query_body("gc", at(60), at(180), 60 * SEC, "rate"));
    assert_values(&single_group(&rate), &[Some(10.0), Some(5.0)]);
}

#[test]
fn counter_restart_gives_no_negative_rate_and_no_spike() {
    let server = Server::start("metrics_counter_restart");
    let base = yesterday();
    let at = |seconds: u64| base + seconds * SEC;
    let point = |seconds, start, value| number(at(seconds), at(start), value, Vec::new());
    server.ingest_metrics(
        "svc",
        vec![sum_of(
            "requests",
            true,
            vec![
                point(30, 0, 1000),
                point(90, 0, 1600),
                point(150, 120, 100),
                point(210, 120, 700),
            ],
        )],
    );
    let result = server.metric_query(query_body("requests", at(60), at(240), 60 * SEC, "rate"));
    assert_values(
        &single_group(&result),
        &[Some(10.0), Some(100.0 / 60.0), Some(10.0)],
    );
}

#[test]
fn up_down_counter_decrease_is_a_value_and_a_negative_rate() {
    let server = Server::start("metrics_up_down");
    let base = yesterday();
    let at = |seconds: u64| base + seconds * SEC;
    let point = |seconds, start, value| number(at(seconds), at(start), value, Vec::new());
    server.ingest_metrics(
        "svc",
        vec![sum_of(
            "queue.depth",
            false,
            vec![
                point(30, 0, 100),
                point(90, 0, 60),
                point(150, 0, 80),
                point(210, 200, 5),
            ],
        )],
    );
    let last = server.metric_query(query_body("queue.depth", at(60), at(240), 60 * SEC, "last"));
    assert_values(&single_group(&last), &[Some(60.0), Some(80.0), Some(5.0)]);
    let rate = server.metric_query(query_body("queue.depth", at(60), at(240), 60 * SEC, "rate"));
    assert_values(
        &single_group(&rate),
        &[Some(-40.0 / 60.0), Some(20.0 / 60.0), None],
    );
}

#[test]
fn sparse_counter_uses_a_baseline_older_than_a_step() {
    let server = Server::start("metrics_sparse");
    let base = yesterday();
    let at = |seconds: u64| base + seconds * SEC;
    server.ingest_metrics(
        "svc",
        vec![sum_of(
            "jobs",
            true,
            vec![
                number(at(10), base, 100, Vec::new()),
                number(at(3570), base, 700, Vec::new()),
            ],
        )],
    );
    let result = server.metric_query(query_body("jobs", at(3540), at(3660), 60 * SEC, "rate"));
    assert_values(&single_group(&result), &[Some(10.0), None]);
}

#[test]
fn names_are_sorted_and_have_day_granularity() {
    let server = Server::start("metrics_names");
    let base = yesterday();
    let point = |time| number(time, base, 1, Vec::new());
    server.ingest_metrics(
        "svc",
        vec![
            gauge_of("zeta", vec![point(base - 10 * SEC)]),
            gauge_of("mid", vec![point(base - 10 * SEC), point(base + 10 * SEC)]),
            gauge_of("alpha", vec![point(base + 10 * SEC)]),
        ],
    );
    let entry = |name: &str| (name.to_owned(), "gauge".to_owned(), "1".to_owned(), 1);
    assert_eq!(
        server.metric_names(base - DAY, base + DAY),
        [entry("alpha"), entry("mid"), entry("zeta")]
    );
    assert_eq!(
        server.metric_names(base, base + DAY),
        [entry("alpha"), entry("mid")]
    );
}

#[test]
fn tags_count_each_series_once_across_days() {
    let server = Server::start("metrics_tags");
    let base = yesterday();
    for service in ["a", "b"] {
        let points = ["cpu0", "cpu1"]
            .into_iter()
            .flat_map(|cpu| {
                [base - 10 * SEC, base + 10 * SEC]
                    .map(|time| number(time, base, 1, vec![attr("cpu", string(cpu))]))
            })
            .collect();
        server.ingest_metrics(service, vec![gauge_of("system.cpu.usage", points)]);
    }
    let tags = server.metric_tags("system.cpu.usage", base - DAY, base + DAY);
    assert_eq!(tags["series"], 4);
    let found = |kind: &str| {
        tags["tags"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["kind"] == kind)
            .unwrap()
            .clone()
    };
    for (kind, key, values) in [
        ("resource", "service.name", ["a", "b"]),
        ("point", "cpu", ["cpu0", "cpu1"]),
    ] {
        let tag = found(kind);
        assert_eq!(tag["key"], key);
        assert_eq!(tag["value_count"], 2);
        let listed: Vec<_> = tag["values"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| (v["value"].as_str().unwrap().to_owned(), v["series"].clone()))
            .collect();
        assert_eq!(listed, values.map(|v| (v.to_owned(), json!(2))));
    }
    assert_eq!(tags["tags"].as_array().unwrap().len(), 2);
}

#[test]
fn names_report_kind_and_unit() {
    let server = Server::start("metrics_names_kinds");
    let base = yesterday();
    let point = vec![number(base + 10 * SEC, base, 1, Vec::new())];
    let unit = |unit: &str, metric: Metric| Metric {
        unit: unit.into(),
        ..metric
    };
    server.ingest_metrics(
        "svc",
        vec![
            unit("By", sum_of("bytes", true, point.clone())),
            unit("{item}", sum_of("queue", false, point.clone())),
            unit("%", gauge_of("load", point.clone())),
            histogram_of(
                "latency",
                vec![histogram_point(base + 10 * SEC, base, [1, 0, 0, 0], "/")],
            ),
            gauge_of("both", point.clone()),
            sum_of("both", true, point),
            summary_of(
                "gc",
                vec![summary_point(base + 10 * SEC, base, 1, 1.0, &[])],
            ),
        ],
    );
    let entry =
        |name: &str, kind: &str, unit: &str| (name.to_owned(), kind.to_owned(), unit.to_owned(), 1);
    assert_eq!(
        server.metric_names(base - DAY, base + DAY),
        [
            entry("both", "gauge", "1"),
            entry("both", "counter", "1"),
            entry("bytes", "counter", "By"),
            entry("gc", "summary", "s"),
            entry("latency", "histogram", "s"),
            entry("load", "gauge", "%"),
            entry("queue", "updowncounter", "{item}"),
        ]
    );
}

#[test]
fn the_ingest_token_cannot_query_metrics() {
    let server = Server::start("metrics_ingest_token");
    let base = yesterday();
    let query = query_body("m", base, base + 60 * SEC, 60 * SEC, "sum");
    let names = json!({
        "start_unix_nano": base.to_string(),
        "end_unix_nano": (base + 60 * SEC).to_string(),
    });
    for (path, body) in [("/api/metrics/query", query), ("/api/metrics/names", names)] {
        let response = server.api_post(path, &[INGEST_AUTH], &body);
        assert_eq!(response.status, 401, "{path}");
    }
}

#[test]
fn one_series_across_two_days_is_one_group() {
    let server = Server::start("metrics_two_days");
    let base = yesterday();
    server.ingest_metrics(
        "svc",
        vec![gauge_of(
            "temperature",
            vec![
                number(base - 30 * SEC, base - DAY, 3, Vec::new()),
                number(base + 30 * SEC, base - DAY, 4, Vec::new()),
            ],
        )],
    );
    let result = server.metric_query(query_body(
        "temperature",
        base - 60 * SEC,
        base + 60 * SEC,
        120 * SEC,
        "sum",
    ));
    assert_values(&single_group(&result), &[Some(7.0)]);
}

#[test]
fn acknowledged_metric_point_survives_kill_and_restart() {
    let server = Server::start("metrics_restart");
    let base = yesterday();
    server.ingest_metrics(
        "svc",
        vec![gauge_of(
            "m",
            vec![number(base + 30 * SEC, base, 7, Vec::new())],
        )],
    );
    let server = server.restart();
    let result = server.metric_query(query_body("m", base, base + 60 * SEC, 60 * SEC, "sum"));
    assert_values(&single_group(&result), &[Some(7.0)]);
}

const SPAN_ERROR: i32 = 2;

impl Server {
    fn ingest_traces(&self, service: &str, spans: Vec<Span>) {
        let body = ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                resource: Some(Resource {
                    attributes: vec![attr("service.name", string(service))],
                }),
                scope_spans: vec![ScopeSpans { scope: None, spans }],
            }],
        }
        .encode_to_vec();
        let length = body.len().to_string();
        let response = exchange(
            self.ingest,
            "/v1/traces",
            &[
                INGEST_AUTH,
                ("content-type", "application/x-protobuf"),
                ("content-length", &length),
            ],
            &body,
        );
        assert_eq!(response.status, 200);
    }

    fn trace_search(&self, body: Value) -> Vec<Value> {
        let response = self.api_post("/api/traces/search", &[READER_AUTH], &body);
        assert_eq!(response.status, 200, "{}", response.text());
        let json: Value = serde_json::from_slice(&response.body).unwrap();
        json["traces"].as_array().unwrap().clone()
    }

    fn trace_get(&self, trace_id: &str) -> Response {
        let body = json!({ "trace_id": trace_id });
        self.api_post("/api/traces/get", &[READER_AUTH], &body)
    }
}

fn trace_span(trace: u8, id: u8, parent: u8, name: &str, start: u64, end: u64) -> Span {
    Span {
        trace_id: vec![trace; 16],
        span_id: vec![id; 8],
        parent_span_id: if parent == 0 {
            Vec::new()
        } else {
            vec![parent; 8]
        },
        name: name.into(),
        start_time_unix_nano: start,
        end_time_unix_nano: end,
        ..Default::default()
    }
}

fn failed(span: Span) -> Span {
    Span {
        status: Some(SpanStatus {
            message: "boom".into(),
            code: SPAN_ERROR,
        }),
        ..span
    }
}

fn trace_hex(trace: u8) -> String {
    format!("{trace:02x}").repeat(16)
}

fn trace_ids(traces: &[Value]) -> Vec<&str> {
    traces
        .iter()
        .map(|trace| trace["trace_id"].as_str().unwrap())
        .collect()
}

#[test]
fn acknowledged_span_survives_kill_and_restart() {
    let server = Server::start("traces_restart");
    let base = yesterday();
    server.ingest_traces(
        "svc",
        vec![trace_span(1, 1, 0, "root", base + SEC, base + 2 * SEC)],
    );
    let server = server.restart();
    let response = server.trace_get(&trace_hex(1));
    assert_eq!(response.status, 200, "{}", response.text());
    let trace: Value = serde_json::from_slice(&response.body).unwrap();
    let names: Vec<_> = trace["spans"]
        .as_array()
        .unwrap()
        .iter()
        .map(|span| span["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["root"]);
}

#[test]
fn trace_search_returns_one_exact_summary() {
    let server = Server::start("traces_summary");
    let base = yesterday();
    let at = |seconds: u64| base + seconds * SEC;
    server.ingest_traces(
        "checkout",
        vec![
            trace_span(1, 1, 0, "GET /cart", at(10), at(13)),
            trace_span(1, 2, 1, "SELECT", at(11), at(12)),
            trace_span(3, 1, 0, "GET /cart", at(20), at(21)),
        ],
    );
    server.ingest_traces(
        "other",
        vec![trace_span(2, 1, 0, "GET /cart", at(30), at(40))],
    );
    let found = server.trace_search(json!({
        "start_unix_nano": base.to_string(),
        "end_unix_nano": (base + DAY).to_string(),
        "service": "checkout",
        "operation": "GET /cart",
        "min_duration_nanos": (2 * SEC).to_string(),
    }));
    assert_eq!(
        found,
        [json!({
            "trace_id": trace_hex(1),
            "start_unix_nano": at(10).to_string(),
            "duration_nanos": (3 * SEC).to_string(),
            "span_count": 2,
            "error": false,
            "root": {"service": "checkout", "name": "GET /cart"},
            "incomplete": false,
        })]
    );
}

#[test]
fn errors_only_finds_a_trace_whose_error_is_on_a_child() {
    let server = Server::start("traces_errors_only");
    let base = yesterday();
    let at = |seconds: u64| base + seconds * SEC;
    server.ingest_traces(
        "checkout",
        vec![
            trace_span(1, 1, 0, "GET /cart", at(10), at(13)),
            failed(trace_span(1, 2, 1, "SELECT", at(11), at(12))),
            trace_span(2, 1, 0, "GET /cart", at(20), at(21)),
        ],
    );
    let body = |errors_only| {
        json!({
            "start_unix_nano": base.to_string(),
            "end_unix_nano": (base + DAY).to_string(),
            "operation": "GET /cart",
            "errors_only": errors_only,
        })
    };
    let all = server.trace_search(body(false));
    assert_eq!(trace_ids(&all), [trace_hex(2), trace_hex(1)]);
    let errors = server.trace_search(body(true));
    assert_eq!(trace_ids(&errors), [trace_hex(1)]);
    assert_eq!(errors[0]["error"], true);
}

#[test]
fn attribute_filter_finds_the_trace_whose_span_carries_it() {
    let server = Server::start("traces_attributes");
    let base = yesterday();
    let at = |seconds: u64| base + seconds * SEC;
    let with_attrs = |span: Span, attributes: Vec<KeyValue>| Span { attributes, ..span };
    server.ingest_traces(
        "checkout",
        vec![
            trace_span(1, 1, 0, "GET /cart", at(10), at(13)),
            with_attrs(
                trace_span(1, 2, 1, "SELECT", at(11), at(12)),
                vec![attr("db.system", string("postgresql"))],
            ),
            with_attrs(
                trace_span(2, 1, 0, "GET /cart", at(20), at(21)),
                vec![attr("db.system", string("mysql"))],
            ),
            with_attrs(
                trace_span(3, 1, 0, "GET /cart", at(30), at(31)),
                vec![attr(
                    "http.status_code",
                    Some(AnyValue {
                        value: Some(Wire::IntValue(500)),
                    }),
                )],
            ),
        ],
    );
    let find = |extra: Value| {
        server.trace_search(with(
            json!({
                "start_unix_nano": base.to_string(),
                "end_unix_nano": (base + DAY).to_string(),
            }),
            extra,
        ))
    };
    let postgres = find(json!({"attributes": {"db.system": "postgresql"}}));
    assert_eq!(trace_ids(&postgres), [trace_hex(1)]);
    let one_span = find(json!({
        "operation": "GET /cart",
        "attributes": {"db.system": "postgresql"},
    }));
    assert!(one_span.is_empty());
    let status = find(json!({"attributes": {"http.status_code": 500}}));
    assert_eq!(trace_ids(&status), [trace_hex(3)]);
    assert!(find(json!({"attributes": {"http.status_code": "500"}})).is_empty());
    assert!(find(json!({"attributes": {"service.name": "checkout"}})).is_empty());
    let bad = server.api_post(
        "/api/traces/search",
        &[READER_AUTH],
        &json!({
            "start_unix_nano": base.to_string(),
            "end_unix_nano": (base + DAY).to_string(),
            "attributes": {"a": null},
        }),
    );
    assert_eq!(bad.status, 400);
}

#[test]
fn a_trace_across_two_days_is_read_whole() {
    let server = Server::start("traces_two_days");
    let (yesterday, today) = (yesterday(), yesterday() + DAY);
    server.ingest_traces(
        "svc",
        vec![
            trace_span(1, 1, 0, "root", yesterday + 10 * SEC, yesterday + 11 * SEC),
            trace_span(1, 2, 1, "child", today + SEC, today + 2 * SEC),
        ],
    );
    let response = server.trace_get(&trace_hex(1));
    assert_eq!(response.status, 200, "{}", response.text());
    let trace: Value = serde_json::from_slice(&response.body).unwrap();
    let names: Vec<_> = trace["spans"]
        .as_array()
        .unwrap()
        .iter()
        .map(|span| span["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["root", "child"]);
    assert_eq!(trace["span_count"], 2);
    assert_eq!(trace["truncated"], false);

    let found = server.trace_search(json!({
        "start_unix_nano": today.to_string(),
        "end_unix_nano": (today + DAY).to_string(),
    }));
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["span_count"], 2);
    assert_eq!(found[0]["root"]["name"], "root");
}

#[test]
fn a_trace_with_only_a_child_has_no_root_and_is_incomplete() {
    let server = Server::start("traces_child_only");
    let base = yesterday();
    server.ingest_traces(
        "svc",
        vec![trace_span(1, 2, 1, "child", base + SEC, base + 2 * SEC)],
    );
    let found = server.trace_search(json!({
        "start_unix_nano": base.to_string(),
        "end_unix_nano": (base + DAY).to_string(),
    }));
    assert_eq!(found[0]["root"], Value::Null);
    assert_eq!(found[0]["incomplete"], true);
}

#[test]
fn unknown_and_malformed_trace_ids_are_refused() {
    let server = Server::start("traces_bad_ids");
    let unknown = server.trace_get(&trace_hex(9));
    assert_eq!(unknown.status, 404);
    assert!(unknown.text().contains("trace not found"));
    assert_eq!(server.trace_get("abc").status, 400);
}

#[test]
fn the_ingest_token_cannot_query_traces() {
    let server = Server::start("traces_ingest_token");
    let base = yesterday();
    let search = json!({
        "start_unix_nano": base.to_string(),
        "end_unix_nano": (base + DAY).to_string(),
    });
    let get = json!({ "trace_id": trace_hex(1) });
    for (path, body) in [("/api/traces/search", search), ("/api/traces/get", get)] {
        let response = server.api_post(path, &[INGEST_AUTH], &body);
        assert_eq!(response.status, 401, "{path}");
    }
}

#[test]
fn oversized_span_names_page_trace_search_under_the_response_cap() {
    let server = Server::start("traces_response_cap");
    let base = yesterday();
    let big = "\u{1}".repeat(300_000);
    for id in 1..=6u8 {
        let start = base + u64::from(id) * SEC;
        server.ingest_traces("svc", vec![trace_span(id, 1, 0, &big, start, start + 1)]);
    }

    let first = json!({
        "start_unix_nano": base.to_string(),
        "end_unix_nano": (base + DAY).to_string(),
        "limit": 10,
    });
    let rest = server.api_post("/api/traces/search", &[READER_AUTH], &first);
    assert_eq!(rest.status, 200, "{}", rest.text());
    let params = json!({"name": "search_traces", "arguments": first});
    let response = server.mcp_with(&[READER_AUTH], &rpc(1, "tools/call", &params));
    assert!(
        response.body.len() <= 2 * tinyobserve_telemetry_api::MAX_RESPONSE_BYTES + 1024,
        "{}",
        response.body.len()
    );
    let (is_error, text) = tool_text(&response);
    assert!(!is_error);
    assert_eq!(text.as_bytes(), rest.body);
    let page: Value = serde_json::from_str(&text).unwrap();
    let count = page["traces"].as_array().unwrap().len();
    assert!((1..6).contains(&count), "{count} traces");
    assert!(!page["next_cursor"].is_null());

    // Each summary alone is under the cap, so the first-item exception does not apply.
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    let mut cut = false;
    for _ in 0..10 {
        let mut body = json!({
            "start_unix_nano": base.to_string(),
            "end_unix_nano": (base + DAY).to_string(),
            "limit": 10,
        });
        if let Some(cursor) = &cursor {
            body["cursor"] = json!(cursor);
        }
        let response = server.api_post("/api/traces/search", &[READER_AUTH], &body);
        assert_eq!(response.status, 200, "{}", response.text());
        assert!(response.body.len() <= tinyobserve_telemetry_api::MAX_RESPONSE_BYTES);
        let json: Value = serde_json::from_slice(&response.body).unwrap();
        let traces = json["traces"].as_array().unwrap();
        seen.extend(trace_ids(traces).into_iter().map(str::to_owned));
        cursor = json["next_cursor"].as_str().map(str::to_owned);
        cut |= traces.len() < 10 && cursor.is_some();
        if cursor.is_none() {
            break;
        }
    }
    assert!(cut, "no response was cut by the cap");
    let expected: Vec<String> = (1..=6).rev().map(trace_hex).collect();
    assert_eq!(seen, expected);
}

#[test]
fn a_very_large_trace_stays_under_the_response_cap() {
    let server = Server::start("trace_get_response_cap");
    let base = yesterday();
    let big = "\u{1}".repeat(300_000);
    let spans = (1..=6u8)
        .map(|id| {
            let start = base + u64::from(id) * SEC;
            trace_span(1, id, u8::from(id > 1), &big, start, start + 1)
        })
        .collect();
    server.ingest_traces("svc", spans);

    let response = server.trace_get(&trace_hex(1));
    assert_eq!(response.status, 200);
    assert!(response.body.len() <= tinyobserve_telemetry_api::MAX_RESPONSE_BYTES);
    let trace: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(trace["truncated"], true);
    assert_eq!(trace["incomplete"], true);
    assert_eq!(trace["span_count"], 6);
    let ids: Vec<&str> = trace["spans"]
        .as_array()
        .unwrap()
        .iter()
        .map(|span| span["span_id"].as_str().unwrap())
        .collect();
    assert!((1..=5).contains(&ids.len()), "{} spans", ids.len());
    let expected: Vec<String> = (1..=u8::try_from(ids.len()).unwrap())
        .map(|id| format!("{id:02x}").repeat(8))
        .collect();
    assert_eq!(ids, expected);
}

const MCP_COOKIE: (&str, &str) = ("cookie", "tinyobserve_session=726561646572");

fn rpc(id: u64, method: &str, params: &Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()
}

fn call(arguments: &Value) -> String {
    rpc(
        1,
        "tools/call",
        &json!({"name": "search_logs", "arguments": arguments}),
    )
}

fn rpc_result(response: &Response) -> Value {
    assert_eq!(response.status, 200, "{}", response.text());
    serde_json::from_slice(&response.body).unwrap()
}

fn tool_text(response: &Response) -> (bool, String) {
    let result = rpc_result(response)["result"].clone();
    let text = result["content"][0]["text"].as_str().unwrap().to_owned();
    (result["isError"].as_bool().unwrap(), text)
}

impl Server {
    fn mcp_call(&self, name: &str, arguments: &Value) -> (bool, String) {
        let params = json!({"name": name, "arguments": arguments});
        tool_text(&self.mcp_with(&[READER_AUTH], &rpc(1, "tools/call", &params)))
    }
}

fn error_code(response: &Response) -> i64 {
    serde_json::from_slice::<Value>(&response.body).unwrap()["error"]["code"]
        .as_i64()
        .unwrap()
}

#[test]
fn mcp_search_logs_returns_the_search_api_lines() {
    let server = Server::start("mcp_search");
    let now = now_nanos();
    server.ingest(
        "a",
        vec![
            record(now - 3000, 13, "POST /pay failed", 500),
            record(now - 2000, 9, "GET /health ok", 200),
            record(now - 1000, 17, "boom failed", 500),
        ],
    );
    server.ingest("b", vec![record(now - 500, 17, "POST /pay failed", 500)]);

    let initialize = |version: &str, headers: &[(&str, &str)]| {
        let body = rpc(7, "initialize", &json!({"protocolVersion": version}));
        rpc_result(&server.mcp_with(headers, &body))
    };
    let reply = initialize("2025-06-18", &[READER_AUTH]);
    assert_eq!(reply["id"], 7);
    assert_eq!(reply["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(reply["result"]["serverInfo"]["name"], "tinyobserve");
    let reply = initialize("1999-01-01", &[READER_AUTH]);
    assert_eq!(reply["result"]["protocolVersion"], "2025-11-25");

    let notification = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    let response = server.mcp_with(&[READER_AUTH], &notification.to_string());
    assert_eq!(response.status, 202);
    assert!(response.body.is_empty());

    for version in ["2025-06-18", "2025-11-25"] {
        let headers = [READER_AUTH, ("mcp-protocol-version", version)];
        let response = server.mcp_with(&headers, &rpc(2, "ping", &json!({})));
        assert_eq!(rpc_result(&response)["result"], json!({}));
    }

    let listed = rpc_result(&server.mcp_with(&[READER_AUTH], &rpc(3, "tools/list", &json!({}))));
    let tools = listed["result"]["tools"].as_array().unwrap();
    let search_tool = tools.iter().find(|t| t["name"] == "search_logs").unwrap();
    assert_eq!(
        search_tool["inputSchema"]["required"],
        json!(["start_unix_nano", "end_unix_nano"])
    );

    let filtered = with(
        range(now),
        json!({
            "service": "a",
            "min_severity": "warn",
            "text": "failed",
            "attributes": {"http.status_code": 500},
        }),
    );
    let response = server.mcp_with(&[READER_AUTH], &call(&filtered));
    let (is_error, text) = tool_text(&response);
    assert!(!is_error);
    assert_eq!(text.as_bytes(), server.search(filtered).body);
    let found: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(found["logs"].as_array().unwrap().len(), 2);

    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut arguments = with(range(now), json!({"service": "a", "limit": 1}));
        if let Some(cursor) = &cursor {
            arguments["cursor"] = json!(cursor);
        }
        let response = server.mcp_with(&[READER_AUTH], &call(&arguments));
        let (is_error, text) = tool_text(&response);
        assert!(!is_error);
        assert_eq!(text.as_bytes(), server.search(arguments).body);
        let page: Value = serde_json::from_str(&text).unwrap();
        seen.extend(times(page["logs"].as_array().unwrap()));
        cursor = page["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen, vec![now - 1000, now - 2000, now - 3000]);
}

#[test]
fn mcp_metric_tools_match_the_metrics_api() {
    let server = Server::start("mcp_metrics");
    let day = yesterday();
    for service in ["a", "b"] {
        let points = vec![number(day + SEC, day, 4, route("/pay"))];
        server.ingest_metrics(service, vec![gauge_of("queue.depth", points)]);
    }
    let (start, end) = (day.to_string(), (day + DAY).to_string());
    let range = json!({"start_unix_nano": start, "end_unix_nano": end});

    let listed = rpc_result(&server.mcp_with(&[READER_AUTH], &rpc(3, "tools/list", &json!({}))));
    let tools = listed["result"]["tools"].as_array().unwrap();
    let required = |name: &str| {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        tool["inputSchema"]["required"].clone()
    };
    assert_eq!(
        required("list_metric_names"),
        json!(["start_unix_nano", "end_unix_nano"])
    );
    assert_eq!(
        required("get_metric_tags"),
        json!(["start_unix_nano", "end_unix_nano", "name"])
    );
    assert_eq!(
        required("query_metrics"),
        json!([
            "start_unix_nano",
            "end_unix_nano",
            "name",
            "step_nanos",
            "aggregation"
        ])
    );

    let schema = tools.iter().find(|t| t["name"] == "query_metrics").unwrap()["inputSchema"]
        ["properties"]["aggregation"]["anyOf"][1]
        .clone();
    assert_eq!(schema["required"], json!(["quantile"]));
    assert_eq!(schema["additionalProperties"], json!(false));
    assert_eq!(schema["properties"]["quantile"]["maximum"], json!(1));

    let query = with(
        range.clone(),
        json!({
            "name": "queue.depth",
            "step_nanos": (3600 * SEC).to_string(),
            "aggregation": "sum",
            "by": ["service.name"],
            "attributes": {"http.route": "/pay"},
        }),
    );
    let tags = with(range.clone(), json!({"name": "queue.depth"}));
    let cases = [
        ("list_metric_names", "/api/metrics/names", range.clone()),
        ("get_metric_tags", "/api/metrics/tags", tags.clone()),
        ("query_metrics", "/api/metrics/query", query.clone()),
    ];
    for (tool, path, arguments) in &cases {
        let (is_error, text) = server.mcp_call(tool, arguments);
        let rest = server.api_post(path, &[READER_AUTH], arguments);
        assert_eq!(rest.status, 200, "{tool}: {}", rest.text());
        assert!(!is_error, "{tool}: {text}");
        assert_eq!(text.as_bytes(), rest.body, "{tool}");
    }

    let backwards = json!({"start_unix_nano": end, "end_unix_nano": start});
    let invalid = [
        ("list_metric_names", "/api/metrics/names", backwards.clone()),
        (
            "get_metric_tags",
            "/api/metrics/tags",
            with(tags, json!({"name": ""})),
        ),
        (
            "query_metrics",
            "/api/metrics/query",
            with(query.clone(), json!({"aggregation": "median"})),
        ),
        (
            "query_metrics",
            "/api/metrics/query",
            with(query.clone(), json!({"aggregation": {"quantile": 1.5}})),
        ),
        (
            "query_metrics",
            "/api/metrics/query",
            with(query, json!({"aggregation": {"quantile": 0.5}})),
        ),
    ];
    for (tool, path, arguments) in &invalid {
        let (is_error, text) = server.mcp_call(tool, arguments);
        let rest = server.api_post(path, &[READER_AUTH], arguments);
        assert_eq!(rest.status, 400, "{tool}");
        assert!(is_error, "{tool}");
        assert_eq!(text.as_bytes(), rest.body, "{tool}");
    }

    let response = server.mcp_with(
        &[READER_AUTH],
        &rpc(
            1,
            "tools/call",
            &json!({"name": "drop_metrics", "arguments": range}),
        ),
    );
    assert_eq!(error_code(&response), -32602);
}

#[test]
fn mcp_refuses_a_missing_or_wrong_token() {
    let server = Server::start("mcp_auth");
    let now = now_nanos();
    server.ingest("a", vec![record(now - 1000, 9, "secret line", 200)]);
    let initialize = rpc(1, "initialize", &json!({"protocolVersion": "2025-11-25"}));
    let search = call(&range(now));

    let wrong = ("authorization", "Bearer wrong");
    for headers in [vec![], vec![wrong], vec![INGEST_AUTH], vec![MCP_COOKIE]] {
        for body in [&initialize, &search] {
            let response = server.mcp_with(&headers, body);
            assert_eq!(response.status, 401, "{headers:?}");
            assert!(!response.text().contains("secret line"));
        }
    }

    let response = exchange(
        server.api,
        "/mcp",
        &[
            ("content-type", "application/json"),
            ("content-length", "1000000"),
        ],
        b"{}",
    );
    assert_eq!(response.status, 401);

    let origin = ("origin", "http://evil.example");
    for headers in [vec![READER_AUTH, origin], vec![origin]] {
        assert_eq!(server.mcp_with(&headers, &initialize).status, 403);
    }
}

#[test]
fn mcp_answers_protocol_errors() {
    let server = Server::start("mcp_errors");
    let now = now_nanos();
    for method in ["GET", "DELETE"] {
        for headers in [&[READER_AUTH][..], &[]] {
            let response = request(method, server.api, "/mcp", headers, b"");
            assert_eq!(response.status, 405, "{method}");
        }
    }
    let response = exchange(
        server.api,
        "/mcp",
        &[READER_AUTH, ("content-type", "text/plain")],
        b"{}",
    );
    assert_eq!(response.status, 415);

    let post = |body: &str| server.mcp_with(&[READER_AUTH], body);
    let response = post("{nope");
    assert_eq!(response.status, 400);
    assert_eq!(error_code(&response), -32700);
    for body in [
        r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#,
        r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#,
    ] {
        let response = post(body);
        assert_eq!(response.status, 400, "{body}");
        assert_eq!(error_code(&response), -32600);
    }
    let response = post(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#);
    assert_eq!(response.status, 202);
    assert!(response.body.is_empty());

    let unknown = rpc(1, "resources/list", &json!({}));
    assert_eq!(error_code(&post(&unknown)), -32601);
    for params in [
        json!({"name": "other", "arguments": {}}),
        json!({"name": "search_logs", "arguments": []}),
    ] {
        assert_eq!(error_code(&post(&rpc(1, "tools/call", &params))), -32602);
    }
    assert_eq!(error_code(&post(&rpc(1, "initialize", &json!({})))), -32602);

    let mut missing = range(now);
    missing.as_object_mut().unwrap().remove("end_unix_nano");
    let (is_error, text) = tool_text(&post(&call(&missing)));
    assert!(is_error);
    assert!(text.contains("end_unix_nano"), "{text}");

    let headers = [READER_AUTH, ("mcp-protocol-version", "1999-01-01")];
    let response = server.mcp_with(&headers, &rpc(1, "ping", &json!({})));
    assert_eq!(response.status, 400);
}

#[test]
fn mcp_search_logs_stays_under_twice_the_cap() {
    let server = Server::start("mcp_response_cap");
    let now = now_nanos();
    let big = "\u{1}".repeat(300_000);
    let records = (1..=6).map(|i| record(now - i * 1000, 9, &big, 200));
    server.ingest("svc", records.collect());

    let arguments = with(range(now), json!({"limit": 10}));
    let rest = server.search(arguments.clone());
    assert!(rest.body.len() <= tinyobserve_telemetry_api::MAX_RESPONSE_BYTES);
    let response = server.mcp_with(&[READER_AUTH], &call(&arguments));
    assert!(
        response.body.len() <= 2 * tinyobserve_telemetry_api::MAX_RESPONSE_BYTES + 1024,
        "{}",
        response.body.len()
    );
    let (is_error, text) = tool_text(&response);
    assert!(!is_error);
    assert_eq!(text.as_bytes(), rest.body);
    let page: Value = serde_json::from_str(&text).unwrap();
    assert!(page["logs"].as_array().unwrap().len() < 10);
    assert!(!page["next_cursor"].is_null());
}

#[test]
fn mcp_trace_tools_return_the_trace_api_bodies() {
    let server = Server::start("mcp_traces");
    let base = yesterday();
    let at = |seconds: u64| base + seconds * SEC;
    server.ingest_traces(
        "checkout",
        vec![
            trace_span(1, 1, 0, "GET /cart", at(10), at(13)),
            trace_span(1, 2, 1, "SELECT", at(11), at(12)),
            trace_span(3, 1, 0, "GET /cart", at(20), at(23)),
        ],
    );
    server.ingest_traces(
        "other",
        vec![trace_span(2, 1, 0, "GET /cart", at(30), at(40))],
    );

    let listed = rpc_result(&server.mcp_with(&[READER_AUTH], &rpc(1, "tools/list", &json!({}))));
    let tools = listed["result"]["tools"].as_array().unwrap();
    let names: Vec<_> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    for expected in ["search_logs", "search_traces", "get_trace"] {
        assert!(names.contains(&expected), "{expected}");
    }
    let required = |name: &str| {
        let tool = tools.iter().find(|tool| tool["name"] == name).unwrap();
        tool["inputSchema"]["required"].clone()
    };
    assert_eq!(
        required("search_traces"),
        json!(["start_unix_nano", "end_unix_nano"])
    );
    assert_eq!(required("get_trace"), json!(["trace_id"]));

    let range = json!({
        "start_unix_nano": base.to_string(),
        "end_unix_nano": (base + DAY).to_string(),
    });
    let filtered = json!({
        "start_unix_nano": base.to_string(),
        "end_unix_nano": (base + DAY).to_string(),
        "service": "checkout",
        "operation": "GET /cart",
        "min_duration_nanos": (2 * SEC).to_string(),
    });
    let (is_error, text) = server.mcp_call("search_traces", &filtered);
    assert!(!is_error);
    let rest = server.api_post("/api/traces/search", &[READER_AUTH], &filtered);
    assert_eq!(text.as_bytes(), rest.body);
    let found: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(found["traces"].as_array().unwrap().len(), 2);

    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut arguments = range.clone();
        arguments["limit"] = json!(1);
        if let Some(cursor) = &cursor {
            arguments["cursor"] = json!(cursor);
        }
        let (is_error, text) = server.mcp_call("search_traces", &arguments);
        assert!(!is_error);
        let rest = server.api_post("/api/traces/search", &[READER_AUTH], &arguments);
        assert_eq!(text.as_bytes(), rest.body);
        let page: Value = serde_json::from_str(&text).unwrap();
        seen.extend(
            trace_ids(page["traces"].as_array().unwrap())
                .into_iter()
                .map(str::to_owned),
        );
        cursor = page["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen.len(), 3);

    let known = json!({"trace_id": trace_hex(1)});
    let (is_error, text) = server.mcp_call("get_trace", &known);
    assert!(!is_error);
    let rest = server.api_post("/api/traces/get", &[READER_AUTH], &known);
    assert_eq!(text.as_bytes(), rest.body);
    let trace: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(trace["spans"].as_array().unwrap().len(), 2);

    let refused = [
        (
            "get_trace",
            "/api/traces/get",
            json!({"trace_id": trace_hex(9)}),
        ),
        ("get_trace", "/api/traces/get", json!({"trace_id": "abc"})),
        (
            "search_traces",
            "/api/traces/search",
            json!({"start_unix_nano": base.to_string()}),
        ),
        (
            "search_traces",
            "/api/traces/search",
            json!({
                "start_unix_nano": base.to_string(),
                "end_unix_nano": (base + DAY).to_string(),
                "nope": 1,
            }),
        ),
    ];
    for (tool, path, arguments) in refused {
        let (is_error, text) = server.mcp_call(tool, &arguments);
        let rest = server.api_post(path, &[READER_AUTH], &arguments);
        assert_ne!(rest.status, 200, "{arguments}");
        assert!(is_error, "{arguments}");
        assert_eq!(text.as_bytes(), rest.body, "{arguments}");
    }

    let params = json!({"name": "get_traces", "arguments": {}});
    let response = server.mcp_with(&[READER_AUTH], &rpc(2, "tools/call", &params));
    assert_eq!(error_code(&response), -32602);
}

#[test]
fn mcp_get_trace_stays_under_twice_the_cap() {
    let server = Server::start("mcp_trace_cap");
    let base = yesterday();
    let big = "\u{1}".repeat(300_000);
    let spans = (1..=6u8)
        .map(|id| {
            let start = base + u64::from(id) * SEC;
            trace_span(1, id, u8::from(id > 1), &big, start, start + 1)
        })
        .collect();
    server.ingest_traces("svc", spans);

    let arguments = json!({"trace_id": trace_hex(1)});
    let rest = server.trace_get(&trace_hex(1));
    assert!(rest.body.len() <= tinyobserve_telemetry_api::MAX_RESPONSE_BYTES);
    let params = json!({"name": "get_trace", "arguments": arguments});
    let response = server.mcp_with(&[READER_AUTH], &rpc(1, "tools/call", &params));
    assert!(
        response.body.len() <= 2 * tinyobserve_telemetry_api::MAX_RESPONSE_BYTES + 1024,
        "{}",
        response.body.len()
    );
    let (is_error, text) = tool_text(&response);
    assert!(!is_error);
    assert_eq!(text.as_bytes(), rest.body);
}
