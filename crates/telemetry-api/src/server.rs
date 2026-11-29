use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{
    AUTHORIZATION, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_SECURITY_POLICY, CONTENT_TYPE,
    HeaderValue, RETRY_AFTER, WWW_AUTHENTICATE, X_CONTENT_TYPE_OPTIONS,
};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::time::timeout;

use tinyobserve_telemetry::{LogStore, QueryError, Search};

use crate::config::Config;
use crate::{Assets, MAX_BODY_BYTES, encode_page, parse_request};

const MAX_IN_FLIGHT: usize = 4;
const JSON: &str = "application/json";
const ASSET_CSP: &str =
    "default-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

type Reply = Response<Full<Bytes>>;

struct State<S> {
    config: Config,
    search: Search<S>,
    permits: Arc<Semaphore>,
    assets: Option<Assets>,
}

pub async fn serve<S: LogStore + 'static>(
    config: Config,
    search: Search<S>,
    assets: Option<Assets>,
) -> std::io::Result<()> {
    let listener = TcpListener::bind(config.listen).await?;
    eprintln!("api listening on {}", listener.local_addr()?);
    run(listener, config, search, assets).await
}

pub async fn run<S: LogStore + 'static>(
    listener: TcpListener,
    config: Config,
    search: Search<S>,
    assets: Option<Assets>,
) -> std::io::Result<()> {
    let read_timeout = Duration::from_secs(config.read_timeout_secs);
    let state = Arc::new(State {
        config,
        search,
        permits: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
        assets,
    });
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(err) => {
                eprintln!("accept failed: {err}");
                continue;
            }
        };
        let state = Arc::clone(&state);
        tokio::spawn(async move {
            let service = service_fn(move |request| {
                let state = Arc::clone(&state);
                async move { Ok::<_, Infallible>(handle(&state, request).await) }
            });
            if let Err(err) = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(read_timeout)
                .serve_connection(TokioIo::new(stream), service)
                .await
            {
                eprintln!("connection failed: {err}");
            }
        });
    }
}

async fn handle<S: LogStore>(state: &State<S>, request: Request<Incoming>) -> Reply {
    if request.uri().path() != "/api/logs/search" {
        if request.method() == Method::GET
            && let Some((body, content_type)) =
                state.assets.and_then(|lookup| lookup(request.uri().path()))
        {
            return asset_reply(body, content_type);
        }
        return error(StatusCode::NOT_FOUND, "unknown path");
    }
    if request.method() != Method::POST {
        return error(StatusCode::METHOD_NOT_ALLOWED, "use POST");
    }
    let authorization = request.headers().get(AUTHORIZATION);
    if !state
        .config
        .accepts(authorization.map(HeaderValue::as_bytes))
    {
        return unauthorized();
    }
    if !media_type_is_json(&request) {
        return error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "content-type must be application/json",
        );
    }
    let declared = request
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<usize>().ok());
    if declared.is_some_and(|length| length > MAX_BODY_BYTES) {
        return too_large();
    }
    let Ok(_permit) = Arc::clone(&state.permits).try_acquire_owned() else {
        return unavailable("too many requests in flight");
    };

    let collecting = Limited::new(request.into_body(), MAX_BODY_BYTES).collect();
    let read_timeout = Duration::from_secs(state.config.read_timeout_secs);
    let body = match timeout(read_timeout, collecting).await {
        Ok(Ok(collected)) => collected.to_bytes(),
        Ok(Err(err)) if err.is::<LengthLimitError>() => return too_large(),
        Ok(Err(err)) => return error(StatusCode::BAD_REQUEST, &err.to_string()),
        Err(_) => return error(StatusCode::REQUEST_TIMEOUT, "request body timed out"),
    };
    let (query, limit, after) = match parse_request(&body) {
        Ok(parsed) => parsed,
        Err(message) => return error(StatusCode::BAD_REQUEST, &message),
    };
    drop(body);

    let search_timeout = Duration::from_secs(state.config.search_timeout_secs);
    match timeout(search_timeout, state.search.logs(query, limit, after)).await {
        Ok(Ok(page)) => json(StatusCode::OK, encode_page(page)),
        Ok(Err(QueryError::InvalidQuery(message))) => error(StatusCode::BAD_REQUEST, message),
        Ok(Err(QueryError::StorageUnavailable)) => unavailable("storage is not available"),
        Ok(Err(QueryError::ReadFailed(_))) => {
            error(StatusCode::INTERNAL_SERVER_ERROR, "search failed")
        }
        Err(_) => unavailable("search timed out"),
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
