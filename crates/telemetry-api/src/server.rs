use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{
    AUTHORIZATION, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_SECURITY_POLICY, CONTENT_TYPE, COOKIE,
    HeaderValue, RETRY_AFTER, SET_COOKIE, WWW_AUTHENTICATE, X_CONTENT_TYPE_OPTIONS,
};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::watch::Receiver;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::timeout;

use tinyobserve_telemetry::{Dashboard, LogStore, MetricStore, QueryError, Search, TraceStore};

use crate::config::Config;
use crate::metrics::{
    encode_metrics, encode_names, encode_tags, parse_metrics_request, parse_names_request,
    parse_tags_request,
};
use crate::traces::{encode_trace, encode_trace_page, parse_trace_request, parse_traces_request};
use crate::{
    Alerts, Assets, MAX_BODY_BYTES, MAX_RESPONSE_BYTES, encode_page, parse_request, session,
};

const MAX_IN_FLIGHT: usize = 4;
const JSON: &str = "application/json";
const ASSET_CSP: &str =
    "default-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

mod mcp;

type Reply = Response<Full<Bytes>>;

struct State<S> {
    config: Config,
    search: Search<S>,
    permits: Arc<Semaphore>,
    assets: Option<Assets>,
    dashboards: Receiver<Vec<Dashboard>>,
}

pub async fn serve<S: LogStore + MetricStore + TraceStore + 'static, L: Alerts>(
    config: Config,
    search: Search<S>,
    assets: Option<Assets>,
    alerts: L,
    dashboards: Receiver<Vec<Dashboard>>,
) -> std::io::Result<()> {
    let listener = TcpListener::bind(config.listen).await?;
    eprintln!("api listening on {}", listener.local_addr()?);
    run(listener, config, search, assets, alerts, dashboards).await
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

pub async fn run<S: LogStore + MetricStore + TraceStore + 'static, L: Alerts>(
    listener: TcpListener,
    config: Config,
    search: Search<S>,
    assets: Option<Assets>,
    alerts: L,
    dashboards: Receiver<Vec<Dashboard>>,
) -> std::io::Result<()> {
    let read_timeout = Duration::from_secs(config.read_timeout_secs);
    let state = Arc::new(State {
        config,
        search,
        permits: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
        assets,
        dashboards,
    });
    let alerts = Arc::new(alerts);
    loop {
        let (stream, _) = accept_with_backoff(|| listener.accept()).await;
        let state = Arc::clone(&state);
        let alerts = Arc::clone(&alerts);
        tokio::spawn(async move {
            let service = service_fn(move |request| {
                let state = Arc::clone(&state);
                let alerts = Arc::clone(&alerts);
                async move { Ok::<_, Infallible>(handle(&state, alerts.as_ref(), request).await) }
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

async fn handle<S: LogStore + MetricStore + TraceStore, L: Alerts>(
    state: &State<S>,
    alerts: &L,
    request: Request<Incoming>,
) -> Reply {
    let path = request.uri().path();
    let mut reply = match path {
        "/api/logs/search" => search(state, request).await,
        "/api/metrics/query" => metrics_query(state, request).await,
        "/api/metrics/names" => metrics_names(state, request).await,
        "/api/metrics/tags" => metrics_tags(state, request).await,
        "/api/traces/search" => traces_search(state, request).await,
        "/api/traces/get" => traces_get(state, request).await,
        "/api/alerts" => alert_states(state, alerts, request).await,
        "/api/dashboards" => dashboard_definitions(state, request).await,
        "/api/session" => session(state, request).await,
        "/mcp" => mcp::handle(state, alerts, request).await,
        _ => {
            if request.method() == Method::GET
                && let Some((body, content_type)) = state.assets.and_then(|lookup| lookup(path))
            {
                return asset_reply(body, content_type);
            }
            return error(StatusCode::NOT_FOUND, "unknown path");
        }
    };
    reply
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    reply
}

fn authorized<S>(state: &State<S>, request: &Request<Incoming>) -> bool {
    let headers = request.headers();
    state
        .config
        .accepts(headers.get(AUTHORIZATION).map(HeaderValue::as_bytes))
        || session::presented(headers.get_all(COOKIE))
            .is_some_and(|token| state.config.accepts_token(&token))
}

async fn read_body(request: Request<Incoming>, read_timeout: Duration) -> Result<Bytes, Reply> {
    let declared = request
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<usize>().ok());
    if declared.is_some_and(|length| length > MAX_BODY_BYTES) {
        return Err(too_large());
    }
    let collecting = Limited::new(request.into_body(), MAX_BODY_BYTES).collect();
    match timeout(read_timeout, collecting).await {
        Ok(Ok(collected)) => Ok(collected.to_bytes()),
        Ok(Err(err)) if err.is::<LengthLimitError>() => Err(too_large()),
        Ok(Err(err)) => Err(error(StatusCode::BAD_REQUEST, &err.to_string())),
        Err(_) => Err(error(StatusCode::REQUEST_TIMEOUT, "request body timed out")),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    token: String,
}

async fn session<S>(state: &State<S>, request: Request<Incoming>) -> Reply {
    let secure = request
        .headers()
        .get("x-forwarded-proto")
        .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"https"));
    match *request.method() {
        Method::DELETE => no_content(&session::clear_cookie(secure)),
        Method::POST => login(state, request, secure).await,
        _ => error(StatusCode::METHOD_NOT_ALLOWED, "use POST or DELETE"),
    }
}

async fn login<S>(state: &State<S>, request: Request<Incoming>, secure: bool) -> Reply {
    if !media_type_is_json(&request) {
        return error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "content-type must be application/json",
        );
    }
    let read_timeout = Duration::from_secs(state.config.read_timeout_secs);
    let body = match read_body(request, read_timeout).await {
        Ok(body) => body,
        Err(reply) => return reply,
    };
    let Ok(login) = serde_json::from_slice::<Login>(&body) else {
        return error(StatusCode::BAD_REQUEST, "body must be {\"token\": \"...\"}");
    };
    if !state.config.accepts_token(login.token.as_bytes()) {
        return unauthorized();
    }
    no_content(&session::set_cookie(&login.token, secure))
}

/// Checks method, token and content type, takes a permit, then reads the body.
/// The permit must be held until the reply is built.
async fn read_request<S>(
    state: &State<S>,
    request: Request<Incoming>,
) -> Result<(Bytes, OwnedSemaphorePermit), Reply> {
    if request.method() != Method::POST {
        return Err(error(StatusCode::METHOD_NOT_ALLOWED, "use POST"));
    }
    if !authorized(state, &request) {
        return Err(unauthorized());
    }
    if !media_type_is_json(&request) {
        return Err(error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "content-type must be application/json",
        ));
    }
    let Ok(permit) = Arc::clone(&state.permits).try_acquire_owned() else {
        return Err(unavailable("too many requests in flight"));
    };
    let read_timeout = Duration::from_secs(state.config.read_timeout_secs);
    let body = read_body(request, read_timeout).await?;
    Ok((body, permit))
}

fn read_failure(kind: &str, err: &QueryError) -> Option<String> {
    if !matches!(err, QueryError::ReadFailed(_)) {
        return None;
    }
    let mut cause = Vec::new();
    let mut source = std::error::Error::source(err);
    while let Some(level) = source {
        cause.push(level.to_string());
        source = level.source();
    }
    Some(format!("{kind} failed: {}", cause.join(": ")))
}

fn query_error(kind: &str, err: QueryError) -> Reply {
    if let Some(line) = read_failure(kind, &err) {
        eprintln!("{line}");
    }
    match err {
        QueryError::InvalidQuery(message) => error(StatusCode::BAD_REQUEST, message),
        QueryError::StorageUnavailable => unavailable("storage is not available"),
        QueryError::ReadFailed(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "search failed"),
        QueryError::NotFound(message) => error(StatusCode::NOT_FOUND, message),
        QueryError::TimedOut => unavailable("storage read timed out"),
        err @ QueryError::MissingQuantile { .. } => {
            error(StatusCode::BAD_REQUEST, &err.to_string())
        }
    }
}

async fn answer<T>(
    kind: &str,
    timeout_secs: u64,
    timed_out: &str,
    work: impl Future<Output = Result<T, QueryError>>,
    encode: impl FnOnce(T) -> Vec<u8>,
) -> Reply {
    match timeout(Duration::from_secs(timeout_secs), work).await {
        Ok(Ok(value)) => json(StatusCode::OK, encode(value)),
        Ok(Err(err)) => query_error(kind, err),
        Err(_) => unavailable(timed_out),
    }
}

async fn search<S: LogStore>(state: &State<S>, request: Request<Incoming>) -> Reply {
    let (body, _permit) = match read_request(state, request).await {
        Ok(read) => read,
        Err(reply) => return reply,
    };
    search_logs(state, &body).await
}

async fn search_logs<S: LogStore>(state: &State<S>, body: &[u8]) -> Reply {
    let (query, limit, after) = match parse_request(body) {
        Ok(parsed) => parsed,
        Err(err) => return error(StatusCode::BAD_REQUEST, &err.to_string()),
    };
    answer(
        "log search",
        state.config.search_timeout_secs,
        "search timed out",
        state.search.logs(query, limit, after),
        |page| encode_page(page, MAX_RESPONSE_BYTES),
    )
    .await
}

async fn metrics_query<S: MetricStore>(state: &State<S>, request: Request<Incoming>) -> Reply {
    let (body, _permit) = match read_request(state, request).await {
        Ok(read) => read,
        Err(reply) => return reply,
    };
    query_metrics(state, &body).await
}

async fn query_metrics<S: MetricStore>(state: &State<S>, body: &[u8]) -> Reply {
    let query = match parse_metrics_request(body) {
        Ok(query) => query,
        Err(err) => return error(StatusCode::BAD_REQUEST, &err.to_string()),
    };
    answer(
        "metric query",
        state.config.search_timeout_secs,
        "query timed out",
        state.search.metrics(query),
        encode_metrics,
    )
    .await
}

async fn metrics_names<S: MetricStore>(state: &State<S>, request: Request<Incoming>) -> Reply {
    let (body, _permit) = match read_request(state, request).await {
        Ok(read) => read,
        Err(reply) => return reply,
    };
    list_metric_names(state, &body).await
}

async fn list_metric_names<S: MetricStore>(state: &State<S>, body: &[u8]) -> Reply {
    let (start, end) = match parse_names_request(body) {
        Ok(range) => range,
        Err(err) => return error(StatusCode::BAD_REQUEST, &err.to_string()),
    };
    answer(
        "metric names",
        state.config.search_timeout_secs,
        "query timed out",
        state.search.metric_names(start, end),
        encode_names,
    )
    .await
}

async fn metrics_tags<S: MetricStore>(state: &State<S>, request: Request<Incoming>) -> Reply {
    let (body, _permit) = match read_request(state, request).await {
        Ok(read) => read,
        Err(reply) => return reply,
    };
    get_metric_tags(state, &body).await
}

async fn get_metric_tags<S: MetricStore>(state: &State<S>, body: &[u8]) -> Reply {
    let (name, start, end) = match parse_tags_request(body) {
        Ok(parsed) => parsed,
        Err(err) => return error(StatusCode::BAD_REQUEST, &err.to_string()),
    };
    answer(
        "metric tags",
        state.config.search_timeout_secs,
        "query timed out",
        state.search.metric_tags(name, start, end),
        encode_tags,
    )
    .await
}

async fn traces_search<S: TraceStore>(state: &State<S>, request: Request<Incoming>) -> Reply {
    let (body, _permit) = match read_request(state, request).await {
        Ok(read) => read,
        Err(reply) => return reply,
    };
    search_traces(state, &body).await
}

async fn search_traces<S: TraceStore>(state: &State<S>, body: &[u8]) -> Reply {
    let (query, limit, after) = match parse_traces_request(body) {
        Ok(parsed) => parsed,
        Err(err) => return error(StatusCode::BAD_REQUEST, &err.to_string()),
    };
    answer(
        "trace search",
        state.config.search_timeout_secs,
        "search timed out",
        state.search.traces(query, limit, after),
        |page| encode_trace_page(page, MAX_RESPONSE_BYTES),
    )
    .await
}

async fn traces_get<S: TraceStore>(state: &State<S>, request: Request<Incoming>) -> Reply {
    let (body, _permit) = match read_request(state, request).await {
        Ok(read) => read,
        Err(reply) => return reply,
    };
    get_trace(state, &body).await
}

async fn get_trace<S: TraceStore>(state: &State<S>, body: &[u8]) -> Reply {
    let trace_id = match parse_trace_request(body) {
        Ok(trace_id) => trace_id,
        Err(err) => return error(StatusCode::BAD_REQUEST, &err.to_string()),
    };
    answer(
        "trace get",
        state.config.search_timeout_secs,
        "query timed out",
        state.search.trace(trace_id),
        |trace| encode_trace(trace, MAX_RESPONSE_BYTES),
    )
    .await
}

async fn alert_states<S, L: Alerts>(
    state: &State<S>,
    alerts: &L,
    request: Request<Incoming>,
) -> Reply {
    let (body, _permit) = match read_request(state, request).await {
        Ok(read) => read,
        Err(reply) => return reply,
    };
    drop(body);
    list_alerts(state, alerts).await
}

async fn list_alerts<S, L: Alerts>(state: &State<S>, alerts: &L) -> Reply {
    let listing = timeout(
        Duration::from_secs(state.config.search_timeout_secs),
        alerts.list(),
    );
    match listing.await {
        Ok(Ok(body)) => json(StatusCode::OK, body),
        Ok(Err(err)) => {
            eprintln!("alerts failed: {err}");
            error(StatusCode::INTERNAL_SERVER_ERROR, "alerts failed")
        }
        Err(_) => unavailable("alerts timed out"),
    }
}

#[derive(Serialize)]
struct Listing<'a> {
    dashboards: &'a [Dashboard],
}

async fn dashboard_definitions<S>(state: &State<S>, request: Request<Incoming>) -> Reply {
    if let Err(reply) = read_request(state, request).await {
        return reply;
    }
    list_dashboards(state)
}

fn list_dashboards<S>(state: &State<S>) -> Reply {
    let encoded = serde_json::to_vec(&Listing {
        dashboards: &state.dashboards.borrow(),
    });
    match encoded {
        Ok(body) => json(StatusCode::OK, body),
        Err(err) => {
            eprintln!("dashboards failed: {err}");
            error(StatusCode::INTERNAL_SERVER_ERROR, "dashboards failed")
        }
    }
}

fn media_type_is_json(request: &Request<Incoming>) -> bool {
    request
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            let media_type = value.split(';').next().unwrap_or_default().trim();
            media_type.eq_ignore_ascii_case(JSON)
        })
}

fn json(status: StatusCode, body: Vec<u8>) -> Reply {
    let mut response = Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(JSON));
    response
}

fn no_content(cookie: &str) -> Reply {
    let mut response = Response::new(Full::new(Bytes::new()));
    *response.status_mut() = StatusCode::NO_CONTENT;
    response.headers_mut().insert(
        SET_COOKIE,
        HeaderValue::from_str(cookie).expect("cookie is printable ASCII"),
    );
    response
}

fn asset_reply(body: &'static [u8], content_type: &'static str) -> Reply {
    let mut response = Response::new(Full::new(Bytes::from_static(body)));
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(ASSET_CSP));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

fn error(status: StatusCode, message: &str) -> Reply {
    json(
        status,
        serde_json::to_vec(&serde_json::json!({ "error": message })).unwrap_or_default(),
    )
}

fn too_large() -> Reply {
    error(StatusCode::PAYLOAD_TOO_LARGE, "request is too large")
}

fn unavailable(message: &str) -> Reply {
    let mut response = error(StatusCode::SERVICE_UNAVAILABLE, message);
    response
        .headers_mut()
        .insert(RETRY_AFTER, HeaderValue::from_static("1"));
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
    fn read_failure_lists_the_cause_chain() {
        let err = QueryError::ReadFailed(Box::new(QueryError::ReadFailed("disk gone".into())));
        let line = read_failure("trace get", &err).unwrap();
        assert!(line.starts_with("trace get failed: "), "{line}");
        assert!(line.ends_with("disk gone"), "{line}");
    }

    #[test]
    fn only_read_failures_are_logged_and_statuses_hold() {
        assert!(read_failure("log search", &QueryError::TimedOut).is_none());
        assert_eq!(
            query_error("log search", QueryError::TimedOut).status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            query_error("log search", QueryError::ReadFailed("x".into())).status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }
}
