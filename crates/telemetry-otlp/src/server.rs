use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{
    AUTHORIZATION, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, HeaderValue, RETRY_AFTER,
    WWW_AUTHENTICATE,
};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use prost::Message;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::time::timeout;

use tinyobserve_telemetry::{
    Error as IngestError, Ingest, LogRecord, LogStore, MetricStore, Point, Signal, Span, TraceStore,
};

use crate::config::Config;
use crate::{
    DecodeError, ExportLogsPartialSuccess, ExportLogsServiceResponse, ExportMetricsPartialSuccess,
    ExportMetricsServiceResponse, ExportTracePartialSuccess, ExportTraceServiceResponse,
    MAX_BODY_BYTES, MAX_NAMED_SET_ASIDE, SetAsideMetric, Status,
};

const MAX_IN_FLIGHT: usize = 4;
const PROTOBUF: &str = "application/x-protobuf";
const SET_ASIDE_LOG_EVERY: Duration = Duration::from_mins(1);

type Reply = Response<Full<Bytes>>;

struct State<S> {
    config: Config,
    ingest: Ingest<S>,
    permits: Arc<Semaphore>,
    set_aside_logged: Mutex<SetAsideLogged>,
    out_of_window_logged: Mutex<HashMap<Signal, Instant>>,
}

type SetAsideLogged = HashMap<(String, String, &'static str), Instant>;

fn read_timeout<S>(state: &State<S>) -> Duration {
    Duration::from_secs(state.config.read_timeout_secs)
}

const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

// Running out of file descriptors fails every accept, so wait instead of spinning.
async fn accept_with_backoff<T, F, Fut>(mut accept: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = std::io::Result<T>>,
{
    loop {
        match accept().await {
            Ok(accepted) => return accepted,
            Err(err) => {
                eprintln!("accept failed: {err}");
                tokio::time::sleep(ACCEPT_BACKOFF).await;
            }
        }
    }
}

pub async fn serve<S: LogStore + MetricStore + TraceStore + 'static>(
    config: Config,
    ingest: Ingest<S>,
) -> std::io::Result<()> {
    let listener = TcpListener::bind(config.listen).await?;
    eprintln!("listening on {}", listener.local_addr()?);
    let state = Arc::new(State {
        config,
        ingest,
        permits: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
        set_aside_logged: Mutex::default(),
        out_of_window_logged: Mutex::default(),
    });
    loop {
        let (stream, _) = accept_with_backoff(|| listener.accept()).await;
        let state = Arc::clone(&state);
        let read_timeout = read_timeout(&state);
        tokio::spawn(async move {
            let service = service_fn(move |request| {
                let state = Arc::clone(&state);
                async move { Ok::<_, Infallible>(handle(&state, request).await) }
            });
            // An idle connection hitting the header read timeout is routine, not a failure.
            if let Err(err) = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(read_timeout)
                .serve_connection(TokioIo::new(stream), service)
                .await
                && !err.is_timeout()
            {
                eprintln!("connection failed: {err}");
            }
        });
    }
}

async fn handle<S: LogStore + MetricStore + TraceStore>(
    state: &State<S>,
    request: Request<Incoming>,
) -> Reply {
    let received = now_nanos();
    let signal = match request.uri().path() {
        "/v1/logs" => Signal::Logs,
        "/v1/metrics" => Signal::Metrics,
        "/v1/traces" => Signal::Traces,
        _ => return refusal(StatusCode::NOT_FOUND, 5, "unknown path"),
    };
    if request.method() != Method::POST {
        return refusal(StatusCode::METHOD_NOT_ALLOWED, 12, "use POST");
    }
    let authorization = request.headers().get(AUTHORIZATION);
    if !state
        .config
        .accepts(authorization.map(HeaderValue::as_bytes))
    {
        return unauthorized();
    }
    if !media_type_is_protobuf(&request) {
        return refusal(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            3,
            "content-type must be application/x-protobuf",
        );
    }
    let gzip = match header_str(&request, CONTENT_ENCODING.as_str()) {
        None => false,
        Some(value) if value.trim().eq_ignore_ascii_case("identity") => false,
        Some(value) if value.trim().eq_ignore_ascii_case("gzip") => true,
        Some(_) => {
            return refusal(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                3,
                "content-encoding must be gzip or identity",
            );
        }
    };
    let declared =
        header_str(&request, CONTENT_LENGTH.as_str()).and_then(|v| v.trim().parse().ok());
    if declared.is_some_and(|length: usize| length > MAX_BODY_BYTES) {
        return too_large();
    }
    if let Err(err) = state.ingest.refuse_if_full() {
        return ingest_reply(Err(err));
    }
    let Ok(_permit) = Arc::clone(&state.permits).try_acquire_owned() else {
        return unavailable(14, "too many requests in flight", "1");
    };

    let batch = {
        let collecting = Limited::new(request.into_body(), MAX_BODY_BYTES).collect();
        let body = match timeout(read_timeout(state), collecting).await {
            Ok(Ok(collected)) => collected.to_bytes(),
            Ok(Err(err)) if err.is::<LengthLimitError>() => return too_large(),
            Ok(Err(err)) => return refusal(StatusCode::BAD_REQUEST, 3, &err.to_string()),
            Err(_) => return refusal(StatusCode::REQUEST_TIMEOUT, 4, "request body timed out"),
        };
        match decode_batch(signal, body, gzip) {
            Ok(batch) => batch,
            Err(DecodeError::TooLarge) => return too_large(),
            Err(err) => return refusal(StatusCode::BAD_REQUEST, 3, &err.to_string()),
        }
    };
    let line = empty_batch_line(
        &mut state
            .set_aside_logged
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
        signal,
        &batch,
        Instant::now(),
    );
    if let Some(line) = line {
        eprintln!("{line}");
    }
    match batch {
        Batch::Logs(records) => {
            let result = state.ingest.logs(records, received).await;
            log_out_of_window(state, signal, &result);
            logs_reply(result)
        }
        Batch::Metrics(points, set_aside, named) => {
            let result = state.ingest.metrics(points, set_aside, received).await;
            log_out_of_window(state, signal, &result);
            if result.is_ok() {
                let lines = set_aside_lines(
                    &mut state
                        .set_aside_logged
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner),
                    named,
                    Instant::now(),
                );
                for line in lines {
                    eprintln!("{line}");
                }
            }
            metrics_reply(result, set_aside)
        }
        Batch::Traces(spans, set_aside) => {
            let result = state.ingest.traces(spans, set_aside, received).await;
            log_out_of_window(state, signal, &result);
            traces_reply(result, set_aside)
        }
    }
}

fn log_out_of_window<S>(state: &State<S>, signal: Signal, result: &Result<u64, IngestError>) {
    let Ok(records) = result else { return };
    let line = out_of_window_line(
        &mut state
            .out_of_window_logged
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
        signal,
        *records,
        Instant::now(),
    );
    if let Some(line) = line {
        eprintln!("{line}");
    }
}

fn noun(signal: Signal) -> &'static str {
    match signal {
        Signal::Logs => "log records",
        Signal::Metrics => "data points",
        Signal::Traces => "spans",
    }
}

fn out_of_window_line(
    logged: &mut HashMap<Signal, Instant>,
    signal: Signal,
    records: u64,
    now: Instant,
) -> Option<String> {
    if records == 0 {
        return None;
    }
    if logged
        .get(&signal)
        .is_some_and(|last| now.saturating_duration_since(*last) < SET_ASIDE_LOG_EVERY)
    {
        return None;
    }
    logged.insert(signal, now);
    Some(format!(
        "set aside {records} {}: timestamp is older than the retention or more than 1h in the future",
        noun(signal)
    ))
}

const OUT_OF_WINDOW_REASON: &str =
    "have a timestamp older than the retention or more than 1h in the future";

/// The rejected total and message of a partial success, or `None` when nothing was set aside.
fn partial_success(signal: Signal, parts: &[(u64, &str)]) -> Option<(i64, String)> {
    let total: u64 = parts.iter().map(|(n, _)| n).sum();
    if total == 0 {
        return None;
    }
    let reasons: Vec<String> = parts
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, reason)| format!("{n} {reason}"))
        .collect();
    let message = format!("set aside {total} {}: {}", noun(signal), reasons.join("; "));
    Some((i64::try_from(total).unwrap_or(i64::MAX), message))
}

// Only called after the commit, so the client never hears about a partial success that was lost.
fn logs_reply(result: Result<u64, IngestError>) -> Reply {
    let Ok(out) = result else {
        return ingest_reply(result);
    };
    let Some((rejected, message)) = partial_success(Signal::Logs, &[(out, OUT_OF_WINDOW_REASON)])
    else {
        return ingest_reply(result);
    };
    let body = ExportLogsServiceResponse {
        partial_success: Some(ExportLogsPartialSuccess {
            rejected_log_records: rejected,
            error_message: message,
        }),
    };
    protobuf_response(StatusCode::OK, body.encode_to_vec())
}

enum Batch {
    Logs(Vec<LogRecord>),
    Metrics(Vec<Point>, u64, Vec<SetAsideMetric>),
    Traces(Vec<Span>, u64),
}

// The raw body is dropped before conversion so it is not held next to the expanded batch.
fn decode_batch(signal: Signal, body: Bytes, gzip: bool) -> Result<Batch, DecodeError> {
    match signal {
        Signal::Metrics => {
            let decoded = crate::decode_metrics(&body, gzip)?;
            drop(body);
            let (points, set_aside, named) = crate::into_points(decoded)?;
            Ok(Batch::Metrics(points, set_aside, named))
        }
        Signal::Traces => {
            let decoded = crate::decode_traces(&body, gzip)?;
            drop(body);
            let (spans, set_aside) = crate::into_spans(decoded)?;
            Ok(Batch::Traces(spans, set_aside))
        }
        Signal::Logs => {
            let decoded = crate::decode(&body, gzip)?;
            drop(body);
            Ok(Batch::Logs(crate::into_records(decoded)?))
        }
    }
}

// Only called after the commit, so the client never hears about a partial success that was lost.
fn traces_reply(result: Result<u64, IngestError>, invalid: u64) -> Reply {
    let Ok(out) = result else {
        return ingest_reply(result);
    };
    let parts = [
        (invalid, "have a missing or invalid trace or span ID"),
        (out, OUT_OF_WINDOW_REASON),
    ];
    let Some((rejected, error_message)) = partial_success(Signal::Traces, &parts) else {
        return ingest_reply(result);
    };
    if invalid > 0 {
        eprintln!("set aside {invalid} spans: trace or span ID is missing or invalid");
    }
    let body = ExportTraceServiceResponse {
        partial_success: Some(ExportTracePartialSuccess {
            rejected_spans: rejected,
            error_message,
        }),
    };
    protobuf_response(StatusCode::OK, body.encode_to_vec())
}

fn empty_batch_line(
    logged: &mut SetAsideLogged,
    signal: Signal,
    batch: &Batch,
    now: Instant,
) -> Option<String> {
    let (empty, noun) = match batch {
        Batch::Logs(records) => (records.is_empty(), "log records"),
        Batch::Metrics(points, set_aside, _) => {
            (points.is_empty() && *set_aside == 0, "data points")
        }
        Batch::Traces(spans, set_aside) => (spans.is_empty() && *set_aside == 0, "spans"),
    };
    if !empty {
        return None;
    }
    let key = (String::new(), String::new(), signal.as_str());
    if logged
        .get(&key)
        .is_some_and(|last| now.saturating_duration_since(*last) < SET_ASIDE_LOG_EVERY)
    {
        return None;
    }
    logged.insert(key, now);
    Some(format!(
        "empty {} batch: the request decoded to no {noun}, check the exporter payload",
        signal.as_str()
    ))
}

fn set_aside_lines(
    logged: &mut SetAsideLogged,
    metrics: Vec<SetAsideMetric>,
    now: Instant,
) -> Vec<String> {
    let mut lines = Vec::new();
    for SetAsideMetric {
        service,
        name,
        kind,
        points,
    } in metrics
    {
        let key = (service, name, kind);
        match logged.get(&key) {
            Some(last) if now.saturating_duration_since(*last) < SET_ASIDE_LOG_EVERY => continue,
            Some(_) => {}
            None if logged.len() >= MAX_NAMED_SET_ASIDE => {
                logged.retain(|_, last| now.saturating_duration_since(*last) < SET_ASIDE_LOG_EVERY);
                // ponytail: a full map drops names until entries expire, the set_aside self-metric still counts them
                if logged.len() >= MAX_NAMED_SET_ASIDE {
                    continue;
                }
            }
            None => {}
        }
        let (service, name, kind) = &key;
        lines.push(format!(
            "set aside {points} data points of {kind} {name:?} from service {service:?}: not supported"
        ));
        logged.insert(key, now);
    }
    lines
}

// Only called after the commit, so the client never hears about a partial success that was lost.
fn metrics_reply(result: Result<u64, IngestError>, unsupported: u64) -> Reply {
    let Ok(out) = result else {
        return ingest_reply(result);
    };
    let parts = [
        (
            unsupported,
            "are exponential histograms, which are not supported",
        ),
        (out, OUT_OF_WINDOW_REASON),
    ];
    let Some((rejected, error_message)) = partial_success(Signal::Metrics, &parts) else {
        return ingest_reply(result);
    };
    let body = ExportMetricsServiceResponse {
        partial_success: Some(ExportMetricsPartialSuccess {
            rejected_data_points: rejected,
            error_message,
        }),
    };
    protobuf_response(StatusCode::OK, body.encode_to_vec())
}

fn ingest_reply(result: Result<u64, IngestError>) -> Reply {
    match result {
        Ok(_) => accepted(),
        Err(IngestError::StorageUnavailable) => unavailable(14, "writer is not available", "1"),
        Err(IngestError::WriteFailed(_)) => unavailable(14, "write failed", "1"),
        Err(IngestError::DiskFull) => unavailable(14, "disk is above its cap", "10"),
    }
}

fn media_type_is_protobuf(request: &Request<Incoming>) -> bool {
    header_str(request, CONTENT_TYPE.as_str()).is_some_and(|value| {
        let media_type = value.split(';').next().unwrap_or_default().trim();
        media_type.eq_ignore_ascii_case(PROTOBUF)
    })
}

fn header_str<'a>(request: &'a Request<Incoming>, name: &str) -> Option<&'a str> {
    request.headers().get(name)?.to_str().ok()
}

fn now_nanos() -> u64 {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
}

fn protobuf_response(status: StatusCode, body: Vec<u8>) -> Reply {
    let mut response = Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(PROTOBUF));
    response
}

fn accepted() -> Reply {
    protobuf_response(StatusCode::OK, Vec::new())
}

fn refusal(status: StatusCode, code: i32, message: &str) -> Reply {
    let body = Status {
        code,
        message: message.to_owned(),
    };
    protobuf_response(status, body.encode_to_vec())
}

fn too_large() -> Reply {
    refusal(StatusCode::PAYLOAD_TOO_LARGE, 8, "request is too large")
}

fn unavailable(code: i32, message: &str, retry_after: &'static str) -> Reply {
    let mut response = refusal(StatusCode::SERVICE_UNAVAILABLE, code, message);
    response
        .headers_mut()
        .insert(RETRY_AFTER, HeaderValue::from_static(retry_after));
    response
}

fn unauthorized() -> Reply {
    let mut response = Response::new(Full::new(Bytes::from_static(b"unauthorized")));
    *response.status_mut() = StatusCode::UNAUTHORIZED;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    response
        .headers_mut()
        .insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ExportLogsServiceRequest, ExportMetricsServiceRequest, ExportTraceServiceRequest, Gauge,
        Metric, NumberDataPoint, ResourceLogs, ResourceMetrics, ScopeLogs, ScopeMetrics, metric,
        number_data_point,
    };

    fn retry_after(reply: &Reply) -> &str {
        reply.headers()[RETRY_AFTER].to_str().unwrap()
    }

    fn body_of(reply: Reply) -> Vec<u8> {
        let mut collecting = std::pin::pin!(reply.into_body().collect());
        let std::task::Poll::Ready(collected) = collecting
            .as_mut()
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
        else {
            panic!("body was not ready");
        };
        collected.unwrap().to_bytes().to_vec()
    }

    fn metric(service: &str, name: &str, kind: &'static str) -> SetAsideMetric {
        SetAsideMetric {
            service: service.into(),
            name: name.into(),
            kind,
            points: 3,
        }
    }

    fn decoded(signal: Signal, body: Vec<u8>) -> Batch {
        decode_batch(signal, Bytes::from(body), false).unwrap()
    }

    #[test]
    fn wrongly_nested_metrics_log_an_empty_batch() {
        let scope = ScopeMetrics::default().encode_to_vec();
        let mut resource = vec![0x9A, 0x06, u8::try_from(scope.len()).unwrap()];
        resource.extend(scope);
        let mut body = vec![0x0A, u8::try_from(resource.len()).unwrap()];
        body.extend(resource);
        let batch = decoded(Signal::Metrics, body);
        assert!(matches!(&batch, Batch::Metrics(points, 0, _) if points.is_empty()));
        assert_eq!(
            empty_batch_line(&mut HashMap::new(), Signal::Metrics, &batch, Instant::now())
                .as_deref(),
            Some(
                "empty metrics batch: the request decoded to no data points, check the exporter payload"
            )
        );
    }

    #[test]
    fn empty_logs_and_traces_requests_log_an_empty_batch() {
        let logs = decoded(
            Signal::Logs,
            ExportLogsServiceRequest::default().encode_to_vec(),
        );
        assert_eq!(
            empty_batch_line(&mut HashMap::new(), Signal::Logs, &logs, Instant::now()).as_deref(),
            Some(
                "empty logs batch: the request decoded to no log records, check the exporter payload"
            )
        );
        let traces = decoded(
            Signal::Traces,
            ExportTraceServiceRequest::default().encode_to_vec(),
        );
        assert_eq!(
            empty_batch_line(&mut HashMap::new(), Signal::Traces, &traces, Instant::now())
                .as_deref(),
            Some("empty traces batch: the request decoded to no spans, check the exporter payload")
        );
    }

    #[test]
    fn non_empty_batches_log_nothing() {
        let logs = ExportLogsServiceRequest {
            resource_logs: vec![ResourceLogs {
                resource: None,
                scope_logs: vec![ScopeLogs {
                    scope: None,
                    log_records: vec![crate::LogRecord::default()],
                }],
            }],
        };
        let batch = decoded(Signal::Logs, logs.encode_to_vec());
        assert_eq!(
            empty_batch_line(&mut HashMap::new(), Signal::Logs, &batch, Instant::now()),
            None
        );

        let gauge = Metric {
            name: "m".into(),
            unit: String::new(),
            data: Some(metric::Data::Gauge(Gauge {
                data_points: vec![NumberDataPoint {
                    start_time_unix_nano: 0,
                    time_unix_nano: 1,
                    value: Some(number_data_point::Value::AsInt(1)),
                    attributes: vec![],
                    flags: 0,
                }],
            })),
        };
        let metrics = ExportMetricsServiceRequest {
            resource_metrics: vec![ResourceMetrics {
                resource: None,
                scope_metrics: vec![ScopeMetrics {
                    scope: None,
                    metrics: vec![gauge],
                }],
            }],
        };
        let batch = decoded(Signal::Metrics, metrics.encode_to_vec());
        assert_eq!(
            empty_batch_line(&mut HashMap::new(), Signal::Metrics, &batch, Instant::now()),
            None
        );
    }

    #[test]
    fn a_batch_with_set_aside_items_logs_no_empty_line() {
        let metrics = Batch::Metrics(vec![], 1, vec![]);
        assert_eq!(
            empty_batch_line(
                &mut HashMap::new(),
                Signal::Metrics,
                &metrics,
                Instant::now()
            ),
            None
        );
        let traces = Batch::Traces(vec![], 1);
        assert_eq!(
            empty_batch_line(&mut HashMap::new(), Signal::Traces, &traces, Instant::now()),
            None
        );
    }

    #[test]
    fn an_empty_batch_is_logged_once_a_minute_per_signal() {
        let (mut logged, t0) = (HashMap::new(), Instant::now());
        let batch = Batch::Traces(vec![], 0);
        let mut line = |signal, batch: &Batch, secs| {
            empty_batch_line(&mut logged, signal, batch, t0 + Duration::from_secs(secs))
        };
        assert!(line(Signal::Traces, &batch, 0).is_some());
        assert_eq!(line(Signal::Traces, &batch, 59), None);
        assert!(line(Signal::Logs, &Batch::Logs(vec![]), 59).is_some());
        assert!(line(Signal::Traces, &batch, 60).is_some());
    }

    #[test]
    fn a_set_aside_metric_is_logged_once_a_minute() {
        let (mut logged, t0) = (HashMap::new(), Instant::now());
        let lines = set_aside_lines(
            &mut logged,
            vec![metric("svc", "m", "exponential histogram")],
            t0,
        );
        assert_eq!(
            lines,
            [
                r#"set aside 3 data points of exponential histogram "m" from service "svc": not supported"#
            ]
        );
        let again = |logged: &mut SetAsideLogged, secs| {
            let at = t0 + Duration::from_secs(secs);
            set_aside_lines(
                logged,
                vec![metric("svc", "m", "exponential histogram")],
                at,
            )
            .len()
        };
        assert_eq!(again(&mut logged, 59), 0);
        assert_eq!(again(&mut logged, 60), 1);
        let other = vec![
            metric("svc", "n", "exponential histogram"),
            metric("other", "m", "exponential histogram"),
        ];
        let at = t0 + Duration::from_secs(61);
        assert_eq!(set_aside_lines(&mut logged, other, at).len(), 2);
    }

    #[test]
    fn a_set_aside_line_escapes_control_characters() {
        let name = "a\nb\u{1b}[31m";
        let lines = set_aside_lines(
            &mut HashMap::new(),
            vec![metric("svc", name, "exponential histogram")],
            Instant::now(),
        );
        assert_eq!(lines.len(), 1);
        assert!(!lines[0].contains(['\n', '\u{1b}']));
    }

    #[test]
    fn the_set_aside_log_memory_is_bounded() {
        let (mut logged, t0) = (HashMap::new(), Instant::now());
        let many = (0..MAX_NAMED_SET_ASIDE)
            .map(|i| metric("svc", &format!("m{i}"), "exponential histogram"))
            .collect();
        assert_eq!(
            set_aside_lines(&mut logged, many, t0).len(),
            MAX_NAMED_SET_ASIDE
        );
        let new = || vec![metric("svc", "new", "exponential histogram")];
        let at = t0 + Duration::from_secs(1);
        assert!(set_aside_lines(&mut logged, new(), at).is_empty());
        assert_eq!(logged.len(), MAX_NAMED_SET_ASIDE);
        let at = t0 + Duration::from_mins(1);
        assert_eq!(set_aside_lines(&mut logged, new(), at).len(), 1);
        assert!(logged.len() <= MAX_NAMED_SET_ASIDE);
    }

    #[test]
    fn set_aside_points_are_reported_as_a_partial_success() {
        let reply = metrics_reply(Ok(0), 3);
        assert_eq!(reply.status(), StatusCode::OK);
        assert_eq!(reply.headers()[CONTENT_TYPE], PROTOBUF);
        let response = ExportMetricsServiceResponse::decode(body_of(reply).as_slice()).unwrap();
        let partial = response.partial_success.unwrap();
        assert_eq!(partial.rejected_data_points, 3);
        assert!(!partial.error_message.is_empty());
    }

    #[test]
    fn nothing_set_aside_is_an_empty_ok() {
        let reply = metrics_reply(Ok(0), 0);
        assert_eq!(reply.status(), StatusCode::OK);
        assert!(body_of(reply).is_empty());
    }

    #[test]
    fn a_failed_commit_never_reports_a_partial_success() {
        let reply = metrics_reply(Err(IngestError::DiskFull), 3);
        assert_eq!(reply.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(retry_after(&reply), "10");
    }

    #[test]
    fn set_aside_spans_are_reported_as_a_partial_success() {
        let reply = traces_reply(Ok(0), 3);
        assert_eq!(reply.status(), StatusCode::OK);
        assert_eq!(reply.headers()[CONTENT_TYPE], PROTOBUF);
        let response = ExportTraceServiceResponse::decode(body_of(reply).as_slice()).unwrap();
        let partial = response.partial_success.unwrap();
        assert_eq!(partial.rejected_spans, 3);
        assert!(!partial.error_message.is_empty());
    }

    #[test]
    fn no_spans_set_aside_is_an_empty_ok() {
        let reply = traces_reply(Ok(0), 0);
        assert_eq!(reply.status(), StatusCode::OK);
        assert!(body_of(reply).is_empty());
    }

    #[test]
    fn a_failed_span_commit_never_reports_a_partial_success() {
        let reply = traces_reply(Err(IngestError::DiskFull), 3);
        assert_eq!(reply.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(retry_after(&reply), "10");
    }

    #[test]
    fn disk_full_is_503_with_a_longer_retry() {
        let reply = ingest_reply(Err(IngestError::DiskFull));
        assert_eq!(reply.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(retry_after(&reply), "10");
    }

    #[test]
    fn other_storage_errors_keep_the_short_retry() {
        for err in [
            IngestError::StorageUnavailable,
            IngestError::WriteFailed("x".into()),
        ] {
            let reply = ingest_reply(Err(err));
            assert_eq!(reply.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(retry_after(&reply), "1");
        }
    }

    #[test]
    fn accept_backs_off_then_recovers() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut calls = 0;
            let start = std::time::Instant::now();
            let accepted = accept_with_backoff(|| {
                calls += 1;
                std::future::ready(if calls <= 2 {
                    Err(std::io::Error::other("too many open files"))
                } else {
                    Ok(calls)
                })
            })
            .await;
            assert_eq!(accepted, 3);
            assert!(start.elapsed() >= 2 * ACCEPT_BACKOFF);
        });
    }

    #[test]
    fn the_message_names_every_non_zero_reason() {
        let reply = metrics_reply(Ok(2), 3);
        let response = ExportMetricsServiceResponse::decode(body_of(reply).as_slice()).unwrap();
        let partial = response.partial_success.unwrap();
        assert_eq!(partial.rejected_data_points, 5);
        assert_eq!(
            partial.error_message,
            "set aside 5 data points: 3 are exponential histograms, which are not \
             supported; 2 have a timestamp older than the retention or more than 1h in the future"
        );
    }

    #[test]
    fn a_zero_reason_is_left_out_of_the_message() {
        let reply = traces_reply(Ok(2), 0);
        let response = ExportTraceServiceResponse::decode(body_of(reply).as_slice()).unwrap();
        let partial = response.partial_success.unwrap();
        assert_eq!(partial.rejected_spans, 2);
        assert_eq!(
            partial.error_message,
            "set aside 2 spans: 2 have a timestamp older than the retention or more than 1h in the future"
        );
    }

    #[test]
    fn out_of_window_logs_are_reported_as_a_partial_success() {
        let reply = logs_reply(Ok(4));
        assert_eq!(reply.status(), StatusCode::OK);
        let response = ExportLogsServiceResponse::decode(body_of(reply).as_slice()).unwrap();
        assert_eq!(response.partial_success.unwrap().rejected_log_records, 4);
        let reply = logs_reply(Ok(0));
        assert!(body_of(reply).is_empty());
        let reply = logs_reply(Err(IngestError::DiskFull));
        assert_eq!(reply.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn out_of_window_is_logged_once_a_minute_per_signal() {
        let (mut logged, t0) = (HashMap::new(), Instant::now());
        let line = out_of_window_line(&mut logged, Signal::Logs, 2, t0);
        assert_eq!(
            line.as_deref(),
            Some(
                "set aside 2 log records: timestamp is older than the retention or more than 1h in the future"
            )
        );
        let at = t0 + Duration::from_secs(59);
        assert!(out_of_window_line(&mut logged, Signal::Logs, 2, at).is_none());
        assert!(out_of_window_line(&mut logged, Signal::Traces, 1, at).is_some());
        let at = t0 + Duration::from_mins(1);
        assert!(out_of_window_line(&mut logged, Signal::Logs, 2, at).is_some());
        assert!(out_of_window_line(&mut logged, Signal::Metrics, 0, at).is_none());
    }
}
