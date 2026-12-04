use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use tinyobserve_telemetry::{
    Aggregation, AnyValue, Cursor, Dashboard, Error, KeyValue, LogCount, LogCountQuery, LogRecord,
    LogStore, MetricGroup, MetricName, MetricNameKind, MetricQuery, MetricResult, MetricStore,
    MetricTags, Page, Panel, PanelQuery, Point, Query, QueryError, Scalar, Search, Span, Tag,
    TagKind, TagValue, TimeRange, TimeseriesPanel, Trace, TracePage, TraceQuery, TraceRoot,
    TraceStore, TraceSummary,
};
use tinyobserve_telemetry_api::{Alerts, AlertsError, Assets, Config, MAX_BODY_BYTES, run};

const AUTH: (&str, &str) = ("authorization", "Bearer secret");
const JSON: (&str, &str) = ("content-type", "application/json");
const VALID: &str = r#"{"start_unix_nano":1,"end_unix_nano":1000}"#;
const LONG_TIMEOUT_SECS: u64 = 60;

struct Fake;

fn page() -> Page {
    Page {
        records: vec![LogRecord {
            time_unix_nano: 9007199254740993,
            observed_time_unix_nano: 0,
            severity_number: 9,
            severity_text: "INFO".into(),
            body: Some(AnyValue::String("hello".into())),
            attributes: Vec::new(),
            resource_attributes: Arc::from(vec![KeyValue {
                key: "service.name".into(),
                value: Some(AnyValue::String("svc".into())),
            }]),
            scope_name: "".into(),
            scope_version: "".into(),
            trace_id: Vec::new(),
            span_id: Vec::new(),
            flags: 0,
        }],
        cursors: vec![Cursor {
            time_unix_nano: 9007199254740993,
            sequence: 1,
        }],
        next: Some(Cursor {
            time_unix_nano: 5,
            sequence: 7,
        }),
    }
}

static DROPPED_SLOW_SCANS: AtomicUsize = AtomicUsize::new(0);

struct CountDrop;

impl Drop for CountDrop {
    fn drop(&mut self) {
        DROPPED_SLOW_SCANS.fetch_add(1, SeqCst);
    }
}

impl LogStore for Fake {
    fn append(&self, _: Vec<LogRecord>) -> impl Future<Output = Result<(), Error>> + Send {
        std::future::ready(Ok(()))
    }

    async fn scan(&self, query: Query, _: usize, _: Option<Cursor>) -> Result<Page, QueryError> {
        match query.service.as_deref() {
            Some("slow") => {
                let _dropped = CountDrop;
                std::future::pending::<()>().await;
                unreachable!()
            }
            Some("down") => Err(QueryError::StorageUnavailable),
            Some("broken") => Err(QueryError::ReadFailed("boom".into())),
            _ => Ok(page()),
        }
    }

    fn count(
        &self,
        _: LogCountQuery,
    ) -> impl Future<Output = Result<Vec<LogCount>, QueryError>> + Send {
        std::future::ready(Ok(Vec::new()))
    }
}

const BROKEN_NAMES_START: u64 = 7;
const HUGE_TAGS: &str =
    "metric has too many series or tag values to list over this range, pick a shorter range";

impl MetricStore for Fake {
    fn append(&self, _: Vec<Point>) -> impl Future<Output = Result<(), Error>> + Send {
        std::future::ready(Ok(()))
    }

    async fn aggregate(&self, query: MetricQuery) -> Result<MetricResult, QueryError> {
        match query.name.as_str() {
            "slow" => {
                std::future::pending::<()>().await;
                unreachable!()
            }
            "down" => Err(QueryError::StorageUnavailable),
            "broken" => Err(QueryError::ReadFailed("boom".into())),
            _ => Ok(MetricResult {
                timestamps_unix_nano: vec![9007199254740993],
                groups: vec![MetricGroup {
                    labels: vec![("host".into(), Some(AnyValue::String("a".into())))],
                    values: vec![None],
                }],
            }),
        }
    }

    async fn names(&self, start: u64, _: u64, _: usize) -> Result<Vec<MetricName>, QueryError> {
        if start == BROKEN_NAMES_START {
            return Err(QueryError::ReadFailed("boom".into()));
        }
        Ok(vec![
            MetricName {
                name: "cpu".into(),
                kind: MetricNameKind::Gauge,
                unit: "1".into(),
                series: 3,
            },
            MetricName {
                name: "mem".into(),
                kind: MetricNameKind::Counter,
                unit: "By".into(),
                series: 1,
            },
        ])
    }

    async fn tags(&self, name: String, _: u64, _: u64) -> Result<MetricTags, QueryError> {
        match name.as_str() {
            "slow" => {
                std::future::pending::<()>().await;
                unreachable!()
            }
            "down" => Err(QueryError::StorageUnavailable),
            "broken" => Err(QueryError::ReadFailed("boom".into())),
            "huge" => Err(QueryError::InvalidQuery(HUGE_TAGS)),
            _ => Ok(MetricTags {
                series: 1,
                tags: vec![Tag {
                    key: "host".into(),
                    kind: TagKind::Resource,
                    value_count: 1,
                    values: vec![TagValue {
                        value: AnyValue::String("a".into()),
                        series: 1,
                    }],
                }],
            }),
        }
    }
}

fn summary(trace: u8) -> TraceSummary {
    TraceSummary {
        trace_id: vec![trace; 16],
        start_unix_nano: 9007199254740993,
        duration_nanos: 5,
        span_count: 1,
        error: false,
        root: Some(TraceRoot {
            service: Some("svc".into()),
            name: "GET /".into(),
        }),
        incomplete: false,
    }
}

fn found_trace() -> Trace {
    Trace {
        summary: summary(0xaa),
        spans: vec![Span {
            trace_id: vec![0xaa; 16],
            span_id: vec![1; 8],
            parent_span_id: Vec::new(),
            trace_state: String::new(),
            flags: 0,
            name: "GET /".into(),
            kind: 2,
            start_time_unix_nano: 9007199254740993,
            end_time_unix_nano: 9007199254740998,
            attributes: Vec::new(),
            events: Vec::new(),
            links: Vec::new(),
            status_code: 0,
            status_message: String::new(),
            resource_attributes: Arc::from(Vec::new()),
            scope_name: "".into(),
            scope_version: "".into(),
        }],
    }
}

impl TraceStore for Fake {
    fn append(&self, _: Vec<Span>) -> impl Future<Output = Result<(), Error>> + Send {
        std::future::ready(Ok(()))
    }

    async fn search_traces(
        &self,
        query: TraceQuery,
        _: usize,
        _: Option<Cursor>,
    ) -> Result<TracePage, QueryError> {
        match query.service.as_deref() {
            Some("slow") => {
                std::future::pending::<()>().await;
                unreachable!()
            }
            Some("down") => Err(QueryError::StorageUnavailable),
            Some("broken") => Err(QueryError::ReadFailed("boom".into())),
            Some("timeout") => Err(QueryError::TimedOut),
            _ => Ok(TracePage {
                traces: vec![summary(0xaa)],
                cursors: vec![Cursor {
                    time_unix_nano: 5,
                    sequence: 7,
                }],
                next: Some(Cursor {
                    time_unix_nano: 5,
                    sequence: 7,
                }),
            }),
        }
    }

    async fn trace(&self, trace_id: Vec<u8>) -> Result<Option<Trace>, QueryError> {
        match trace_id[0] {
            0xaa => Ok(Some(found_trace())),
            0xbb => {
                std::future::pending::<()>().await;
                unreachable!()
            }
            0xcc => Err(QueryError::StorageUnavailable),
            0xdd => Err(QueryError::ReadFailed("boom".into())),
            0xee => Err(QueryError::TimedOut),
            _ => Ok(None),
        }
    }
}

fn fake_asset(path: &str) -> Option<(&'static [u8], &'static str)> {
    (path == "/").then_some((b"<p>hi</p>", "text/html; charset=utf-8"))
}

struct FakeAlerts(Result<Vec<u8>, &'static str>);

impl Alerts for FakeAlerts {
    fn list(&self) -> impl Future<Output = Result<Vec<u8>, AlertsError>> + Send {
        std::future::ready(
            self.0
                .clone()
                .map_err(|message| AlertsError::Store(message.into())),
        )
    }
}

struct PendingAlerts;

impl Alerts for PendingAlerts {
    fn list(&self) -> impl Future<Output = Result<Vec<u8>, AlertsError>> + Send {
        std::future::pending()
    }
}

const NO_ALERTS: &[u8] = br#"{"monitors":[]}"#;

fn start(read_timeout_secs: u64, search_timeout_secs: u64) -> SocketAddr {
    start_with(
        read_timeout_secs,
        search_timeout_secs,
        None,
        FakeAlerts(Ok(NO_ALERTS.to_vec())),
    )
}

fn start_with(
    read_timeout_secs: u64,
    search_timeout_secs: u64,
    assets: Option<Assets>,
    alerts: impl Alerts,
) -> SocketAddr {
    start_with_dashboards(
        read_timeout_secs,
        search_timeout_secs,
        assets,
        alerts,
        tokio::sync::watch::channel(Vec::new()).1,
    )
}

fn start_with_dashboards(
    read_timeout_secs: u64,
    search_timeout_secs: u64,
    assets: Option<Assets>,
    alerts: impl Alerts,
    dashboards: tokio::sync::watch::Receiver<Vec<Dashboard>>,
) -> SocketAddr {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                sender.send(listener.local_addr().unwrap()).unwrap();
                let config = Config {
                    listen: listener.local_addr().unwrap(),
                    tokens: vec!["secret".into(), "other".into()],
                    read_timeout_secs,
                    search_timeout_secs,
                };
                let _ = run(
                    listener,
                    config,
                    Search::new(Fake),
                    assets,
                    alerts,
                    dashboards,
                )
                .await;
            });
    });
    receiver.recv().unwrap()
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

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }

    fn error(&self) -> String {
        self.json()["error"].as_str().unwrap().to_owned()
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
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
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

fn post(addr: SocketAddr, headers: &[(&str, &str)], body: &str) -> Response {
    let mut headers = headers.to_vec();
    let length = body.len().to_string();
    headers.push(("content-length", &length));
    exchange(addr, "POST", "/api/logs/search", &headers, body.as_bytes())
}

fn search(addr: SocketAddr, body: &str) -> Response {
    post(addr, &[AUTH, JSON], body)
}

fn eventually<T>(mut attempt: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(value) = attempt() {
            return value;
        }
        assert!(Instant::now() < deadline, "condition not reached in time");
        thread::sleep(Duration::from_millis(50));
    }
}

fn stall_mid_body(addr: SocketAddr, count: usize) -> Vec<TcpStream> {
    let stalled_head = head(
        "POST",
        "/api/logs/search",
        &[AUTH, JSON, ("content-length", "1000")],
    );
    (0..count)
        .map(|_| {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream.write_all(stalled_head.as_bytes()).unwrap();
            stream.write_all(&[b' '; 10]).unwrap();
            stream.flush().unwrap();
            stream
        })
        .collect()
}

#[test]
fn unknown_path_wins_over_a_missing_token() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let response = exchange(addr, "POST", "/api/other", &[], b"");
    assert_eq!(response.status, 404);
    assert_eq!(response.error(), "unknown path");
}

#[test]
fn serves_an_asset_without_auth() {
    let addr = start_with(
        LONG_TIMEOUT_SECS,
        LONG_TIMEOUT_SECS,
        Some(fake_asset),
        FakeAlerts(Ok(NO_ALERTS.to_vec())),
    );
    let response = exchange(addr, "GET", "/", &[], b"");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"<p>hi</p>");
    assert_eq!(
        response.header("content-type"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(response.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(response.header("cache-control"), Some("no-cache"));
    assert!(
        response
            .header("content-security-policy")
            .unwrap()
            .contains("default-src 'self'")
    );
}

#[test]
fn unknown_asset_path_is_404() {
    let addr = start_with(
        LONG_TIMEOUT_SECS,
        LONG_TIMEOUT_SECS,
        Some(fake_asset),
        FakeAlerts(Ok(NO_ALERTS.to_vec())),
    );
    let response = exchange(addr, "GET", "/missing", &[], b"");
    assert_eq!(response.status, 404);
    assert_eq!(response.error(), "unknown path");
}

#[test]
fn without_a_lookup_root_is_404() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let response = exchange(addr, "GET", "/", &[], b"");
    assert_eq!(response.status, 404);
    assert_eq!(response.error(), "unknown path");
}

#[test]
fn only_get_serves_assets() {
    let addr = start_with(
        LONG_TIMEOUT_SECS,
        LONG_TIMEOUT_SECS,
        Some(fake_asset),
        FakeAlerts(Ok(NO_ALERTS.to_vec())),
    );
    for method in ["POST", "HEAD", "DELETE"] {
        let response = exchange(addr, method, "/", &[("content-length", "0")], b"");
        assert_eq!(response.status, 404, "{method}");
    }
}

#[test]
fn method_wins_over_a_missing_token() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let response = exchange(addr, "GET", "/api/logs/search", &[], b"");
    assert_eq!(response.status, 405);
}

#[test]
fn token_wins_over_the_content_type() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let response = post(addr, &[("content-type", "text/plain")], VALID);
    assert_eq!(response.status, 401);
}

#[test]
fn missing_or_wrong_token_is_refused() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    for headers in [
        vec![JSON],
        vec![("authorization", "Bearer wrong"), JSON],
        vec![("authorization", "Basic secret"), JSON],
    ] {
        let response = post(addr, &headers, VALID);
        assert_eq!(response.status, 401);
        assert_eq!(response.header("www-authenticate"), Some("Bearer"));
    }
}

#[test]
fn api_token_is_accepted() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    for token in ["Bearer secret", "Bearer other"] {
        let response = post(addr, &[("authorization", token), JSON], VALID);
        assert_eq!(response.status, 200);
        assert_eq!(response.header("content-type"), Some("application/json"));
        let json = response.json();
        assert_eq!(json["logs"][0]["time_unix_nano"], "9007199254740993");
        assert_eq!(json["next_cursor"], "5.7");
    }
}

#[test]
fn content_type_wins_over_the_declared_length() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let too_long = (MAX_BODY_BYTES + 1).to_string();
    let response = exchange(
        addr,
        "POST",
        "/api/logs/search",
        &[
            AUTH,
            ("content-type", "text/plain"),
            ("content-length", &too_long),
        ],
        b"",
    );
    assert_eq!(response.status, 415);
}

#[test]
fn declared_length_over_the_limit_is_413() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let too_long = (MAX_BODY_BYTES + 1).to_string();
    let response = exchange(
        addr,
        "POST",
        "/api/logs/search",
        &[AUTH, JSON, ("content-length", &too_long)],
        b"{}",
    );
    assert_eq!(response.status, 413);
}

#[test]
fn streamed_body_over_the_limit_is_413() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let chunk = vec![b' '; MAX_BODY_BYTES + 1];
    let mut body = format!("{:x}\r\n", chunk.len()).into_bytes();
    body.extend_from_slice(&chunk);
    body.extend_from_slice(b"\r\n0\r\n\r\n");
    let response = exchange(
        addr,
        "POST",
        "/api/logs/search",
        &[AUTH, JSON, ("transfer-encoding", "chunked")],
        &body,
    );
    assert_eq!(response.status, 413);
}

#[test]
fn stalled_body_times_out() {
    let addr = start(1, LONG_TIMEOUT_SECS);
    let mut stalled = stall_mid_body(addr, 1).remove(0);
    stalled
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut raw = Vec::new();
    let _ = stalled.read_to_end(&mut raw);
    assert_eq!(parse(&raw).status, 408);
}

#[test]
fn stalled_headers_are_closed() {
    let addr = start(1, LONG_TIMEOUT_SECS);
    let mut stalled = TcpStream::connect(addr).unwrap();
    stalled
        .write_all(b"POST /api/logs/search HTTP/1.1\r\nhost: tinyobserve\r\n")
        .unwrap();
    assert_eq!(search(addr, VALID).status, 200);

    stalled
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut raw = Vec::new();
    if let Err(err) = stalled.read_to_end(&mut raw) {
        use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset};
        assert!(
            matches!(err.kind(), ConnectionReset | ConnectionAborted | BrokenPipe),
            "connection still open: {err}"
        );
    }
}

#[test]
fn requests_beyond_the_in_flight_limit_get_503_then_recover() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let mut stalled = stall_mid_body(addr, 4);

    let refused = eventually(|| {
        let response = search(addr, VALID);
        (response.status == 503).then_some(response)
    });
    assert_eq!(refused.header("retry-after"), Some("1"));

    stalled.clear();
    eventually(|| (search(addr, VALID).status == 200).then_some(()));
}

#[test]
fn slow_searches_time_out_and_free_their_permits() {
    let addr = start(LONG_TIMEOUT_SECS, 1);
    let slow = r#"{"start_unix_nano":1,"end_unix_nano":1000,"service":"slow"}"#;
    let workers: Vec<_> = (0..4)
        .map(|_| thread::spawn(move || search(addr, slow)))
        .collect();
    for worker in workers {
        let response = worker.join().unwrap();
        assert_eq!(response.status, 503);
        assert_eq!(response.error(), "search timed out");
        assert_eq!(response.header("retry-after"), Some("1"));
    }
    assert_eq!(search(addr, slow).error(), "search timed out");
    // Each timed-out search dropped its storage future.
    assert_eq!(DROPPED_SLOW_SCANS.load(SeqCst), 5);
    assert_eq!(search(addr, VALID).status, 200);
}

#[test]
fn malformed_requests_get_400() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let bodies = [
        "not json",
        r#"{"start_unix_nano":1,"end_unix_nano":1000,"nope":1}"#,
        r#"{"start_unix_nano":1,"end_unix_nano":1000,"cursor":"x"}"#,
        r#"{"start_unix_nano":5,"end_unix_nano":5}"#,
        r#"{"start_unix_nano":0,"end_unix_nano":2678400000000001}"#,
        r#"{"start_unix_nano":"abc","end_unix_nano":1000}"#,
        r#"{"start_unix_nano":1.5,"end_unix_nano":1000}"#,
        r#"{"start_unix_nano":1,"end_unix_nano":1000,"attributes":{"a":null}}"#,
        r#"{"start_unix_nano":1,"end_unix_nano":1000,"limit":0}"#,
    ];
    for body in bodies {
        let response = search(addr, body);
        assert_eq!(response.status, 400, "{body}");
        assert!(!response.error().is_empty());
    }
    for (body, message) in [
        (
            r#"{"start_unix_nano":"abc","end_unix_nano":1000}"#,
            "start_unix_nano must be an integer or a decimal string",
        ),
        (
            r#"{"start_unix_nano":1,"end_unix_nano":1000,"cursor":"x"}"#,
            "cursor is malformed",
        ),
    ] {
        let response = search(addr, body);
        assert_eq!(response.status, 400, "{body}");
        assert_eq!(response.error(), message);
    }
}

#[test]
fn storage_errors_map_to_503_and_500() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let down = search(
        addr,
        r#"{"start_unix_nano":1,"end_unix_nano":1000,"service":"down"}"#,
    );
    assert_eq!(down.status, 503);
    assert_eq!(down.header("retry-after"), Some("1"));
    let broken = search(
        addr,
        r#"{"start_unix_nano":1,"end_unix_nano":1000,"service":"broken"}"#,
    );
    assert_eq!(broken.status, 500);
    assert_eq!(broken.error(), "search failed");
}

fn session_post(addr: SocketAddr, headers: &[(&str, &str)], body: &str) -> Response {
    let mut headers = headers.to_vec();
    let length = body.len().to_string();
    headers.push(("content-length", &length));
    exchange(addr, "POST", "/api/session", &headers, body.as_bytes())
}

fn login(addr: SocketAddr, token: &str) -> Response {
    session_post(addr, &[JSON], &format!(r#"{{"token":"{token}"}}"#))
}

fn session_cookie(response: &Response) -> String {
    let set_cookie = response.header("set-cookie").unwrap();
    set_cookie.split(';').next().unwrap().to_owned()
}

fn search_with_cookies(addr: SocketAddr, cookies: &[&str]) -> Response {
    let mut headers = vec![JSON];
    headers.extend(cookies.iter().map(|cookie| ("cookie", *cookie)));
    post(addr, &headers, VALID)
}

#[test]
fn login_sets_a_strict_http_only_cookie() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let response = login(addr, "secret");
    assert_eq!(response.status, 204);
    let cookie = response.header("set-cookie").unwrap();
    for part in [
        "HttpOnly",
        "SameSite=Strict",
        "Path=/api",
        "Max-Age=2592000",
    ] {
        assert!(cookie.contains(part), "{cookie}");
    }
    assert!(!cookie.contains("Secure"));
}

#[test]
fn login_behind_https_proxy_adds_secure() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let response = session_post(
        addr,
        &[JSON, ("x-forwarded-proto", "HTTPS")],
        r#"{"token":"secret"}"#,
    );
    assert_eq!(response.status, 204);
    assert!(response.header("set-cookie").unwrap().ends_with("; Secure"));
}

#[test]
fn login_with_a_wrong_token_is_refused() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let response = login(addr, "wrong");
    assert_eq!(response.status, 401);
    assert!(response.header("set-cookie").is_none());
}

#[test]
fn login_requires_a_json_body() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    for content_type in ["text/plain", "application/x-www-form-urlencoded"] {
        let response = session_post(
            addr,
            &[("content-type", content_type)],
            r#"{"token":"secret"}"#,
        );
        assert_eq!(response.status, 415, "{content_type}");
    }
    for body in [r#"{"token":"secret","extra":1}"#, "not json", "{}"] {
        assert_eq!(session_post(addr, &[JSON], body).status, 400, "{body}");
    }
}

#[test]
fn login_body_is_limited() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let body = format!(r#"{{"token":"{}"}}"#, "a".repeat(MAX_BODY_BYTES));
    assert_eq!(session_post(addr, &[JSON], &body).status, 413);
}

#[test]
fn session_only_allows_post_and_delete() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    for method in ["GET", "PUT", "OPTIONS"] {
        let response = exchange(addr, method, "/api/session", &[], b"");
        assert_eq!(response.status, 405, "{method}");
    }
}

#[test]
fn logout_clears_the_cookie() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let response = exchange(addr, "DELETE", "/api/session", &[], b"");
    assert_eq!(response.status, 204);
    let cookie = response.header("set-cookie").unwrap();
    assert!(cookie.contains("Max-Age=0") && cookie.contains("Path=/api"));
    assert!(!cookie.contains("Secure"));
    let response = exchange(
        addr,
        "DELETE",
        "/api/session",
        &[("x-forwarded-proto", "https")],
        b"",
    );
    assert!(response.header("set-cookie").unwrap().contains("Secure"));
}

#[test]
fn the_login_cookie_authorizes_search() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    for token in ["secret", "other"] {
        let cookie = session_cookie(&login(addr, token));
        assert_eq!(search_with_cookies(addr, &[&cookie]).status, 200, "{token}");
    }
}

#[test]
fn bad_cookies_are_unauthorized() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let good = session_cookie(&login(addr, "secret"));
    let revoked = "tinyobserve_session=72656d6f766564";
    let cases: [&[&str]; 7] = [
        &["tinyobserve_session=77726f6e67"],
        &["tinyobserve_session=zz"],
        &["tinyobserve_session=abc"],
        &["tinyobserve_session="],
        &[&good, &good],
        &[revoked],
        &[],
    ];
    for cookies in cases {
        let response = search_with_cookies(addr, cookies);
        assert_eq!(response.status, 401, "{cookies:?}");
        assert_eq!(response.header("www-authenticate"), Some("Bearer"));
    }
}

#[test]
fn bearer_wins_over_a_bad_cookie() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let response = post(
        addr,
        &[AUTH, JSON, ("cookie", "tinyobserve_session=zz")],
        VALID,
    );
    assert_eq!(response.status, 200);
}

#[test]
fn cookie_search_still_needs_a_json_content_type() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let cookie = session_cookie(&login(addr, "secret"));
    let response = post(
        addr,
        &[("content-type", "text/plain"), ("cookie", &cookie)],
        VALID,
    );
    assert_eq!(response.status, 415);
}

#[test]
fn the_server_never_sends_cors_headers() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    for path in ["/api/logs/search", "/api/session"] {
        let response = exchange(
            addr,
            "OPTIONS",
            path,
            &[("origin", "http://evil.test")],
            b"",
        );
        assert!(
            response
                .headers
                .iter()
                .all(|(name, _)| !name.starts_with("access-control-")),
            "{path}"
        );
    }
}

#[test]
fn search_and_session_replies_are_not_cached() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let replies = [
        search(addr, VALID),
        post(addr, &[JSON], VALID),
        login(addr, "secret"),
        login(addr, "wrong"),
        exchange(addr, "DELETE", "/api/session", &[], b""),
    ];
    for response in replies {
        assert_eq!(response.header("cache-control"), Some("no-store"));
    }
}

const METRICS: &str = "/api/metrics/query";
const NAMES: &str = "/api/metrics/names";
const TAGS: &str = "/api/metrics/tags";

fn metrics_body(name: &str, step: u64) -> String {
    format!(
        r#"{{"name":"{name}","start_unix_nano":0,"end_unix_nano":1000,"step_nanos":{step},"aggregation":"sum"}}"#
    )
}

const NAMES_BODY: &str = r#"{"start_unix_nano":1,"end_unix_nano":1000}"#;

fn tags_body(name: &str) -> String {
    format!(r#"{{"name":"{name}","start_unix_nano":1,"end_unix_nano":1000}}"#)
}

fn post_to(path: &str, addr: SocketAddr, headers: &[(&str, &str)], body: &str) -> Response {
    let mut headers = headers.to_vec();
    let length = body.len().to_string();
    headers.push(("content-length", &length));
    exchange(addr, "POST", path, &headers, body.as_bytes())
}

fn each_metric_path() -> [(&'static str, String); 3] {
    [
        (METRICS, metrics_body("m", 100)),
        (NAMES, NAMES_BODY.to_owned()),
        (TAGS, tags_body("m")),
    ]
}

#[test]
fn metric_endpoints_refuse_missing_and_wrong_tokens() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    for (path, body) in each_metric_path() {
        for headers in [vec![JSON], vec![("authorization", "Bearer wrong"), JSON]] {
            let response = post_to(path, addr, &headers, &body);
            assert_eq!(response.status, 401, "{path}");
            assert_eq!(response.header("www-authenticate"), Some("Bearer"));
        }
    }
}

#[test]
fn metric_endpoints_accept_a_bearer_token_and_a_session_cookie() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let cookie = session_cookie(&login(addr, "secret"));
    for (path, body) in each_metric_path() {
        let bearer = post_to(path, addr, &[AUTH, JSON], &body);
        assert_eq!(bearer.status, 200, "{path}");
        assert_eq!(bearer.header("content-type"), Some("application/json"));
        assert_eq!(bearer.header("cache-control"), Some("no-store"));
        let cookied = post_to(path, addr, &[JSON, ("cookie", &cookie)], &body);
        assert_eq!(cookied.status, 200, "{path}");
    }
}

#[test]
fn metric_endpoints_only_take_post() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    for (path, _) in each_metric_path() {
        assert_eq!(exchange(addr, "GET", path, &[], b"").status, 405, "{path}");
    }
}

#[test]
fn metric_endpoints_need_a_json_content_type() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let cookie = session_cookie(&login(addr, "secret"));
    for (path, body) in each_metric_path() {
        let plain = post_to(path, addr, &[AUTH, ("content-type", "text/plain")], &body);
        assert_eq!(plain.status, 415, "{path}");
        let cookied = post_to(
            path,
            addr,
            &[("content-type", "text/plain"), ("cookie", &cookie)],
            &body,
        );
        assert_eq!(cookied.status, 415, "{path}");
    }
}

#[test]
fn malformed_metric_requests_get_400() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    for body in [
        "not json",
        r#"{"name":"m","start_unix_nano":0,"end_unix_nano":1000,"step_nanos":10}"#,
        r#"{"name":"m","start_unix_nano":0,"end_unix_nano":1000,"step_nanos":10,"aggregation":"median"}"#,
        r#"{"name":"m","start_unix_nano":0,"end_unix_nano":1000,"step_nanos":-1,"aggregation":"sum"}"#,
    ] {
        let response = post_to(METRICS, addr, &[AUTH, JSON], body);
        assert_eq!(response.status, 400, "{body}");
        assert!(!response.error().is_empty());
    }
    let response = post_to(
        METRICS,
        addr,
        &[AUTH, JSON],
        r#"{"name":"m","start_unix_nano":0,"end_unix_nano":1000,"step_nanos":10,"aggregation":{"quantile":1.5}}"#,
    );
    assert_eq!(response.status, 400);
    assert!(response.error().contains("quantile must be from 0 to 1"));
    for body in ["not json", r#"{"start_unix_nano":1}"#] {
        assert_eq!(
            post_to(NAMES, addr, &[AUTH, JSON], body).status,
            400,
            "{body}"
        );
    }
    for body in [
        "not json",
        r#"{"start_unix_nano":1,"end_unix_nano":1000}"#,
        r#"{"name":"m","start_unix_nano":1}"#,
        r#"{"name":"m","start_unix_nano":1,"end_unix_nano":1000,"x":1}"#,
    ] {
        assert_eq!(
            post_to(TAGS, addr, &[AUTH, JSON], body).status,
            400,
            "{body}"
        );
    }
}

#[test]
fn use_case_errors_come_back_as_400() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let response = post_to(METRICS, addr, &[AUTH, JSON], &metrics_body("m", 0));
    assert_eq!(response.status, 400);
    assert!(response.error().contains("step"));
    let empty_range = r#"{"start_unix_nano":5,"end_unix_nano":5}"#;
    assert_eq!(post_to(NAMES, addr, &[AUTH, JSON], empty_range).status, 400);
    let empty_tag_range = r#"{"name":"m","start_unix_nano":5,"end_unix_nano":5}"#;
    assert_eq!(
        post_to(TAGS, addr, &[AUTH, JSON], empty_tag_range).status,
        400
    );
    assert_eq!(
        post_to(TAGS, addr, &[AUTH, JSON], &tags_body("")).status,
        400
    );
}

#[test]
fn metric_query_returns_the_documented_shape() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let json = post_to(METRICS, addr, &[AUTH, JSON], &metrics_body("m", 100)).json();
    assert_eq!(
        json,
        serde_json::json!({
            "timestamps_unix_nano": ["9007199254740993"],
            "groups": [{"labels": {"host": "a"}, "values": [null]}]
        })
    );
    let names = post_to(NAMES, addr, &[AUTH, JSON], NAMES_BODY).json();
    assert_eq!(
        names,
        serde_json::json!({
            "metrics": [
                {"name": "cpu", "kind": "gauge", "unit": "1", "series": 3},
                {"name": "mem", "kind": "counter", "unit": "By", "series": 1}
            ],
            "truncated": false
        })
    );
    let tags = post_to(TAGS, addr, &[AUTH, JSON], &tags_body("m")).json();
    assert_eq!(
        tags,
        serde_json::json!({
            "series": 1,
            "tags": [{
                "key": "host",
                "kind": "resource",
                "value_count": 1,
                "values": [{"value": "a", "series": 1}]
            }]
        })
    );
}

#[test]
fn a_metric_with_too_many_series_gets_400_with_the_message() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let response = post_to(TAGS, addr, &[AUTH, JSON], &tags_body("huge"));
    assert_eq!(response.status, 400);
    assert_eq!(response.error(), HUGE_TAGS);
}

#[test]
fn slow_and_failing_tag_reads_map_to_503_and_500() {
    let addr = start(LONG_TIMEOUT_SECS, 1);
    let slow = post_to(TAGS, addr, &[AUTH, JSON], &tags_body("slow"));
    assert_eq!(slow.status, 503);
    assert_eq!(slow.error(), "query timed out");
    assert_eq!(slow.header("retry-after"), Some("1"));
    assert_eq!(
        post_to(TAGS, addr, &[AUTH, JSON], &tags_body("down")).status,
        503
    );
    let broken = post_to(TAGS, addr, &[AUTH, JSON], &tags_body("broken"));
    assert_eq!(broken.status, 500);
    assert_eq!(broken.error(), "search failed");
}

#[test]
fn slow_metric_queries_time_out_and_free_their_permits() {
    let addr = start(LONG_TIMEOUT_SECS, 1);
    let slow = metrics_body("slow", 100);
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let slow = slow.clone();
            thread::spawn(move || post_to(METRICS, addr, &[AUTH, JSON], &slow))
        })
        .collect();
    for worker in workers {
        let response = worker.join().unwrap();
        assert_eq!(response.status, 503);
        assert_eq!(response.error(), "query timed out");
        assert_eq!(response.header("retry-after"), Some("1"));
    }
    assert_eq!(post_to(METRICS, addr, &[AUTH, JSON], &slow).status, 503);
    assert_eq!(
        post_to(METRICS, addr, &[AUTH, JSON], &metrics_body("m", 100)).status,
        200
    );
}

#[test]
fn metric_storage_errors_map_to_503_and_500() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let down = post_to(METRICS, addr, &[AUTH, JSON], &metrics_body("down", 100));
    assert_eq!(down.status, 503);
    assert_eq!(down.header("retry-after"), Some("1"));
    let broken = post_to(METRICS, addr, &[AUTH, JSON], &metrics_body("broken", 100));
    assert_eq!(broken.status, 500);
    assert_eq!(broken.error(), "search failed");
}

const TRACES: &str = "/api/traces/search";
const TRACE: &str = "/api/traces/get";

fn traces_body(service: &str) -> String {
    format!(r#"{{"start_unix_nano":0,"end_unix_nano":1000,"service":"{service}"}}"#)
}

fn trace_body(byte: &str) -> String {
    format!(r#"{{"trace_id":"{}"}}"#, byte.repeat(16))
}

fn each_trace_path() -> [(&'static str, String); 2] {
    [(TRACES, traces_body("svc")), (TRACE, trace_body("aa"))]
}

#[test]
fn trace_endpoints_refuse_missing_and_wrong_tokens() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    for (path, body) in each_trace_path() {
        for headers in [vec![JSON], vec![("authorization", "Bearer wrong"), JSON]] {
            let response = post_to(path, addr, &headers, &body);
            assert_eq!(response.status, 401, "{path}");
            assert_eq!(response.header("www-authenticate"), Some("Bearer"));
        }
    }
}

#[test]
fn trace_endpoints_accept_a_bearer_token_and_a_session_cookie() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let cookie = session_cookie(&login(addr, "secret"));
    for (path, body) in each_trace_path() {
        let bearer = post_to(path, addr, &[AUTH, JSON], &body);
        assert_eq!(bearer.status, 200, "{path}");
        assert_eq!(bearer.header("content-type"), Some("application/json"));
        assert_eq!(bearer.header("cache-control"), Some("no-store"));
        let cookied = post_to(path, addr, &[JSON, ("cookie", &cookie)], &body);
        assert_eq!(cookied.status, 200, "{path}");
    }
}

#[test]
fn trace_endpoints_only_take_post_with_json() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    for (path, body) in each_trace_path() {
        assert_eq!(exchange(addr, "GET", path, &[], b"").status, 405, "{path}");
        let plain = post_to(path, addr, &[AUTH, ("content-type", "text/plain")], &body);
        assert_eq!(plain.status, 415, "{path}");
    }
}

#[test]
fn malformed_trace_requests_get_400() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    for body in [
        "not json",
        r#"{"start_unix_nano":1}"#,
        r#"{"start_unix_nano":1,"end_unix_nano":2,"nope":1}"#,
        r#"{"start_unix_nano":1,"end_unix_nano":2,"cursor":"x"}"#,
        r#"{"start_unix_nano":1,"end_unix_nano":2,"limit":0}"#,
        r#"{"start_unix_nano":5,"end_unix_nano":5}"#,
    ] {
        let response = post_to(TRACES, addr, &[AUTH, JSON], body);
        assert_eq!(response.status, 400, "{body}");
        assert!(!response.error().is_empty());
    }
    let short = format!(r#"{{"trace_id":"{}"}}"#, "a".repeat(31));
    for body in [
        "not json",
        "{}",
        r#"{"trace_id":7}"#,
        &short,
        r#"{"trace_id":"aa","x":1}"#,
    ] {
        let response = post_to(TRACE, addr, &[AUTH, JSON], body);
        assert_eq!(response.status, 400, "{body}");
    }
    let response = post_to(TRACE, addr, &[AUTH, JSON], "{}");
    assert_eq!(response.error(), "trace_id must be 32 hex characters");
}

#[test]
fn an_unknown_trace_is_404() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let response = post_to(TRACE, addr, &[AUTH, JSON], &trace_body("00"));
    assert_eq!(response.status, 404);
    assert_eq!(
        response.json(),
        serde_json::json!({"error": "trace not found"})
    );
}

#[test]
fn trace_endpoints_return_the_documented_shapes() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let summary = serde_json::json!({
        "trace_id": "aa".repeat(16),
        "start_unix_nano": "9007199254740993",
        "duration_nanos": "5",
        "span_count": 1,
        "error": false,
        "root": {"service": "svc", "name": "GET /"},
        "incomplete": false,
    });
    let page = post_to(TRACES, addr, &[AUTH, JSON], &traces_body("svc")).json();
    assert_eq!(
        page,
        serde_json::json!({"traces": [summary], "next_cursor": "5.7"})
    );
    let upper = format!(r#"{{"trace_id":"{}"}}"#, "AA".repeat(16));
    let trace = post_to(TRACE, addr, &[AUTH, JSON], &upper).json();
    assert_eq!(trace["trace_id"], summary["trace_id"]);
    assert_eq!(trace["truncated"], false);
    assert_eq!(trace["spans"][0]["span_id"], "01".repeat(8));
    assert_eq!(trace["spans"][0]["parent_span_id"], "");
    assert_eq!(trace["spans"][0]["end_time_unix_nano"], "9007199254740998");
}

#[test]
fn slow_trace_requests_time_out_and_free_their_permits() {
    let addr = start(LONG_TIMEOUT_SECS, 1);
    for (path, slow, fine) in [
        (TRACES, traces_body("slow"), traces_body("svc")),
        (TRACE, trace_body("bb"), trace_body("aa")),
    ] {
        let workers: Vec<_> = (0..4)
            .map(|_| {
                let slow = slow.clone();
                thread::spawn(move || post_to(path, addr, &[AUTH, JSON], &slow))
            })
            .collect();
        for worker in workers {
            let response = worker.join().unwrap();
            assert_eq!(response.status, 503, "{path}");
            assert_eq!(response.header("retry-after"), Some("1"));
        }
        assert_eq!(
            post_to(path, addr, &[AUTH, JSON], &fine).status,
            200,
            "{path}"
        );
    }
}

#[test]
fn a_storage_timeout_is_a_503_with_retry_after() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    for (path, body) in [(TRACES, traces_body("timeout")), (TRACE, trace_body("ee"))] {
        let response = post_to(path, addr, &[AUTH, JSON], &body);
        assert_eq!(response.status, 503, "{path}");
        assert_eq!(response.header("retry-after"), Some("1"));
        assert_eq!(response.error(), "storage read timed out");
    }
}

#[test]
fn trace_storage_errors_map_to_503_and_500() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    for (path, down, broken) in [
        (TRACES, traces_body("down"), traces_body("broken")),
        (TRACE, trace_body("cc"), trace_body("dd")),
    ] {
        let down = post_to(path, addr, &[AUTH, JSON], &down);
        assert_eq!(down.status, 503, "{path}");
        assert_eq!(down.header("retry-after"), Some("1"));
        let broken = post_to(path, addr, &[AUTH, JSON], &broken);
        assert_eq!(broken.status, 500, "{path}");
        assert_eq!(broken.error(), "search failed");
    }
}

const ALERTS: &str = "/api/alerts";

#[test]
fn alerts_with_bearer_returns_the_listed_json() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let response = post_to(ALERTS, addr, &[AUTH, JSON], "");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, NO_ALERTS);
    assert_eq!(response.header("content-type"), Some("application/json"));
    assert_eq!(response.header("cache-control"), Some("no-store"));
}

#[test]
fn alerts_with_session_cookie_is_accepted() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let cookie = session_cookie(&login(addr, "secret"));
    let response = post_to(ALERTS, addr, &[JSON, ("cookie", &cookie)], "");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, NO_ALERTS);
}

#[test]
fn alerts_without_token_or_with_unknown_token_is_401() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    for headers in [vec![JSON], vec![("authorization", "Bearer wrong"), JSON]] {
        let response = post_to(ALERTS, addr, &headers, "");
        assert_eq!(response.status, 401);
        assert_eq!(response.header("www-authenticate"), Some("Bearer"));
    }
}

#[test]
fn alerts_need_post_and_json() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    assert_eq!(exchange(addr, "GET", ALERTS, &[AUTH], b"").status, 405);
    assert_eq!(post_to(ALERTS, addr, &[AUTH], "").status, 415);
}

#[test]
fn alerts_failure_is_500() {
    let addr = start_with(
        LONG_TIMEOUT_SECS,
        LONG_TIMEOUT_SECS,
        None,
        FakeAlerts(Err("boom")),
    );
    let response = post_to(ALERTS, addr, &[AUTH, JSON], "");
    assert_eq!(response.status, 500);
    assert_eq!(response.error(), "alerts failed");
}

#[test]
fn alerts_that_never_answer_time_out() {
    let addr = start_with(LONG_TIMEOUT_SECS, 1, None, PendingAlerts);
    let response = post_to(ALERTS, addr, &[AUTH, JSON], "");
    assert_eq!(response.status, 503);
    assert_eq!(response.error(), "alerts timed out");
    assert_eq!(response.header("retry-after"), Some("1"));
}

fn mcp_call(addr: SocketAddr, params: &Value) -> Response {
    let body =
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params});
    post_to("/mcp", addr, &[AUTH, JSON], &body.to_string())
}

fn call_tool(addr: SocketAddr, name: &str) -> (bool, String) {
    let reply = mcp_call(addr, &serde_json::json!({"name": name})).json();
    let result = &reply["result"];
    (
        result["isError"].as_bool().unwrap(),
        result["content"][0]["text"].as_str().unwrap().to_owned(),
    )
}

#[test]
fn list_monitors_returns_the_alerts_body() {
    let body = br#"{"monitors":[{"name":"m","state":"firing"}]}"#;
    let addr = start_with(
        LONG_TIMEOUT_SECS,
        LONG_TIMEOUT_SECS,
        None,
        FakeAlerts(Ok(body.to_vec())),
    );
    let rest = post_to(ALERTS, addr, &[AUTH, JSON], "");
    let (is_error, text) = call_tool(addr, "list_monitors");
    assert!(!is_error);
    assert_eq!(text.as_bytes(), rest.body);
    assert_eq!(text.as_bytes(), body);
}

#[test]
fn list_monitors_failures_are_tool_errors() {
    let failing = start_with(
        LONG_TIMEOUT_SECS,
        LONG_TIMEOUT_SECS,
        None,
        FakeAlerts(Err("boom")),
    );
    let rest = post_to(ALERTS, failing, &[AUTH, JSON], "");
    assert_eq!(
        call_tool(failing, "list_monitors"),
        (true, String::from_utf8(rest.body).unwrap())
    );

    let pending = start_with(LONG_TIMEOUT_SECS, 1, None, PendingAlerts);
    let rest = post_to(ALERTS, pending, &[AUTH, JSON], "");
    assert_eq!(
        call_tool(pending, "list_monitors"),
        (true, String::from_utf8(rest.body).unwrap())
    );
}

#[test]
fn list_monitors_takes_no_arguments() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let params = serde_json::json!({"name": "list_monitors", "arguments": {"x": 1}});
    assert_eq!(mcp_call(addr, &params).json()["error"]["code"], -32602);
}

#[test]
fn tools_list_has_read_only_monitor_and_dashboard_tools() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
    let listed = post_to("/mcp", addr, &[AUTH, JSON], body).json();
    let tools = listed["result"]["tools"].as_array().unwrap();
    for name in ["list_monitors", "list_dashboards"] {
        let tool = tools.iter().find(|tool| tool["name"] == name);
        assert_eq!(tool.unwrap()["annotations"]["readOnlyHint"], true);
    }
}

#[test]
fn tools_list_describes_every_query_tool_input() {
    use serde_json::json;
    use std::collections::BTreeSet;

    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
    let listed = post_to("/mcp", addr, &[AUTH, JSON], body).json();
    let tools = listed["result"]["tools"].as_array().unwrap();
    let input = |name: &str| -> (Value, BTreeSet<String>) {
        let tool = tools.iter().find(|tool| tool["name"] == name).unwrap();
        let mut schema = tool["inputSchema"].clone();
        let required = schema.as_object_mut().unwrap().remove("required").unwrap();
        let required = required.as_array().unwrap();
        let required = required.iter().map(|v| v.as_str().unwrap().to_owned());
        (schema, required.collect())
    };
    let object = |properties: Value| json!({"type": "object", "additionalProperties": false, "properties": properties});
    let set = |names: &[&str]| -> BTreeSet<String> { names.iter().map(|n| (*n).into()).collect() };

    let nanos = json!({"oneOf": [
        {"type": "integer", "minimum": 0},
        {"type": "string", "pattern": "^[0-9]+$"},
    ]});
    let attributes = json!({
        "type": "object",
        "additionalProperties": {"type": ["string", "number", "boolean"]},
    });
    let limit = json!({"type": ["integer", "null"], "minimum": 1});
    let cursor = json!({"type": ["string", "null"], "pattern": "^[0-9]+\\.[0-9]+$"});
    let string_or_null = json!({"type": ["string", "null"]});

    assert_eq!(
        input("search_logs"),
        (
            object(json!({
                "start_unix_nano": nanos,
                "end_unix_nano": nanos,
                "service": string_or_null,
                "text": string_or_null,
                "min_severity": {"enum": ["trace", "debug", "info", "warn", "error", "fatal", null]},
                "attributes": attributes,
                "limit": limit,
                "cursor": cursor,
            })),
            set(&["start_unix_nano", "end_unix_nano"]),
        )
    );
    assert_eq!(
        input("search_traces"),
        (
            object(json!({
                "start_unix_nano": nanos,
                "end_unix_nano": nanos,
                "service": string_or_null,
                "operation": string_or_null,
                "min_duration_nanos": {"oneOf": [
                    {"type": "integer", "minimum": 0},
                    {"type": "string", "pattern": "^[0-9]+$"},
                    {"type": "null"},
                ]},
                "attributes": attributes,
                "errors_only": {"type": "boolean"},
                "limit": limit,
                "cursor": cursor,
            })),
            set(&["start_unix_nano", "end_unix_nano"]),
        )
    );
    assert_eq!(
        input("get_trace"),
        (
            object(json!({"trace_id": {"type": "string", "pattern": "^[0-9a-fA-F]{32}$"}})),
            set(&["trace_id"]),
        )
    );
    assert_eq!(
        input("list_metric_names"),
        (
            object(json!({"start_unix_nano": nanos, "end_unix_nano": nanos})),
            set(&["start_unix_nano", "end_unix_nano"]),
        )
    );
    assert_eq!(
        input("get_metric_tags"),
        (
            object(json!({
                "name": {"type": "string"},
                "start_unix_nano": nanos,
                "end_unix_nano": nanos,
            })),
            set(&["name", "start_unix_nano", "end_unix_nano"]),
        )
    );
    assert_eq!(
        input("query_metrics"),
        (
            object(json!({
                "name": {"type": "string"},
                "start_unix_nano": nanos,
                "end_unix_nano": nanos,
                "step_nanos": nanos,
                "aggregation": {"anyOf": [
                    {"enum": ["sum", "avg", "min", "max", "last", "rate", "p50", "p95", "p99"]},
                    {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["quantile"],
                        "properties": {"quantile": {"type": "number", "minimum": 0, "maximum": 1}},
                    },
                ]},
                "attributes": attributes,
                "by": {"type": "array", "items": {"type": "string"}},
            })),
            set(&[
                "name",
                "start_unix_nano",
                "end_unix_nano",
                "step_nanos",
                "aggregation"
            ]),
        )
    );
}

const DASHBOARDS: &str = "/api/dashboards";
const NO_DASHBOARDS: &[u8] = br#"{"dashboards":[]}"#;

fn dashboard(name: &str) -> Dashboard {
    let panel = Panel::Timeseries(TimeseriesPanel {
        title: None,
        query: PanelQuery {
            metric: "m".into(),
            aggregation: Aggregation::P95,
            by: vec!["route".into()],
            attributes: [("ok".to_string(), Scalar::Bool(true))].into(),
        },
        thresholds: None,
    });
    Dashboard {
        name: name.into(),
        title: "T".into(),
        range: TimeRange::Hours6,
        variable: None,
        panels: vec![panel],
    }
}

fn start_with_live_dashboards() -> (SocketAddr, tokio::sync::watch::Sender<Vec<Dashboard>>) {
    let (source, receiver) = tokio::sync::watch::channel(vec![dashboard("a"), dashboard("b")]);
    let addr = start_with_dashboards(
        LONG_TIMEOUT_SECS,
        LONG_TIMEOUT_SECS,
        None,
        FakeAlerts(Ok(NO_ALERTS.to_vec())),
        receiver,
    );
    (addr, source)
}

fn start_with_a_dashboard() -> SocketAddr {
    start_with_live_dashboards().0
}

#[test]
fn dashboards_follow_the_live_source() {
    let (addr, source) = start_with_live_dashboards();
    let names = |response: &Response| {
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        body["dashboards"]
            .as_array()
            .unwrap()
            .iter()
            .map(|dashboard| dashboard["name"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(&post_to(DASHBOARDS, addr, &[AUTH, JSON], "")),
        ["a", "b"]
    );
    source.send_replace(vec![dashboard("c")]);
    assert_eq!(names(&post_to(DASHBOARDS, addr, &[AUTH, JSON], "")), ["c"]);
}

#[test]
fn list_dashboards_returns_the_live_dashboards_body() {
    let (addr, source) = start_with_live_dashboards();
    let rest = post_to(DASHBOARDS, addr, &[AUTH, JSON], "");
    let (is_error, text) = call_tool(addr, "list_dashboards");
    assert!(!is_error);
    assert_eq!(text.as_bytes(), rest.body);
    assert!(text.contains(r#""metric":"m""#));

    source.send_replace(vec![dashboard("c")]);
    let rest = post_to(DASHBOARDS, addr, &[AUTH, JSON], "");
    let (_, text) = call_tool(addr, "list_dashboards");
    assert_eq!(text.as_bytes(), rest.body);
    let listed: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(listed["dashboards"][0]["name"], "c");
    assert_eq!(listed["dashboards"].as_array().unwrap().len(), 1);
}

#[test]
fn list_dashboards_takes_no_arguments() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let params = serde_json::json!({"name": "list_dashboards", "arguments": {"x": 1}});
    assert_eq!(mcp_call(addr, &params).json()["error"]["code"], -32602);
}

#[test]
fn dashboards_with_bearer_return_the_definitions_in_config_order() {
    let addr = start_with_a_dashboard();
    let response = post_to(DASHBOARDS, addr, &[AUTH, JSON], "");
    assert_eq!(response.status, 200);
    let panel = r#"{"kind":"timeseries","title":null,"query":{"metric":"m","aggregation":"p95","by":["route"],"attributes":{"ok":true}}}"#;
    let one =
        |name: &str| format!(r#"{{"name":"{name}","title":"T","range":"6h","panels":[{panel}]}}"#);
    assert_eq!(
        String::from_utf8(response.body.clone()).unwrap(),
        format!(r#"{{"dashboards":[{},{}]}}"#, one("a"), one("b"))
    );
    assert_eq!(response.header("content-type"), Some("application/json"));
    assert_eq!(response.header("cache-control"), Some("no-store"));
}

#[test]
fn dashboards_with_session_cookie_are_accepted() {
    let addr = start_with_a_dashboard();
    let cookie = session_cookie(&login(addr, "secret"));
    let response = post_to(DASHBOARDS, addr, &[JSON, ("cookie", &cookie)], "");
    assert_eq!(response.status, 200);
}

#[test]
fn dashboards_without_token_or_with_unknown_token_are_401() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    for headers in [vec![JSON], vec![("authorization", "Bearer wrong"), JSON]] {
        let response = post_to(DASHBOARDS, addr, &headers, "");
        assert_eq!(response.status, 401);
        assert_eq!(response.header("www-authenticate"), Some("Bearer"));
    }
}

#[test]
fn dashboards_need_post_and_json() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    assert_eq!(exchange(addr, "GET", DASHBOARDS, &[AUTH], b"").status, 405);
    assert_eq!(post_to(DASHBOARDS, addr, &[AUTH], "").status, 415);
}

#[test]
fn no_dashboards_gives_an_empty_list() {
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let response = post_to(DASHBOARDS, addr, &[AUTH, JSON], "");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, NO_DASHBOARDS);
}

const SEARCH: &str = "/api/logs/search";
const LOG_FAILURES_ENV: &str = "TINYOBSERVE_TEST_LOG_READ_FAILURES";

#[test]
fn read_failures_log_one_line_per_request_kind() {
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "read_failures_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(LOG_FAILURES_ENV, "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&child.stderr);
    assert!(child.status.success(), "child failed: {stderr}");
    for line in [
        "log search failed: boom",
        "metric query failed: boom",
        "metric names failed: boom",
        "metric tags failed: boom",
        "trace search failed: boom",
        "trace get failed: boom",
    ] {
        let count = stderr.lines().filter(|found| *found == line).count();
        assert_eq!(count, 1, "{line:?} seen {count} times in: {stderr}");
    }
}

#[test]
fn read_failures_child() {
    if std::env::var_os(LOG_FAILURES_ENV).is_none() {
        return;
    }
    let addr = start(LONG_TIMEOUT_SECS, LONG_TIMEOUT_SECS);
    let names_body = format!(r#"{{"start_unix_nano":{BROKEN_NAMES_START},"end_unix_nano":1000}}"#);
    let requests = [
        (
            SEARCH,
            r#"{"start_unix_nano":1,"end_unix_nano":1000,"service":"broken"}"#.to_owned(),
        ),
        (METRICS, metrics_body("broken", 100)),
        (NAMES, names_body),
        (TAGS, tags_body("broken")),
        (TRACES, traces_body("broken")),
        (TRACE, trace_body("dd")),
    ];
    for (path, body) in requests {
        let response = post_to(path, addr, &[AUTH, JSON], &body);
        assert_eq!(response.status, 500, "{path}");
        assert_eq!(response.error(), "search failed");
    }
    let timed_out = post_to(TRACES, addr, &[AUTH, JSON], &traces_body("timeout"));
    assert_eq!(timed_out.status, 503);
}
