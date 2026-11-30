use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

use tinyobserve_telemetry::{Error as IngestError, Ingest, LogStore};

use crate::config::Config;
use crate::{DecodeError, MAX_BODY_BYTES, Status};

const MAX_IN_FLIGHT: usize = 4;
const PROTOBUF: &str = "application/x-protobuf";

type Reply = Response<Full<Bytes>>;

struct State<S> {
    config: Config,
    ingest: Ingest<S>,
    permits: Arc<Semaphore>,
}

fn read_timeout<S>(state: &State<S>) -> Duration {
    Duration::from_secs(state.config.read_timeout_secs)
}

pub async fn serve<S: LogStore + 'static>(
    config: Config,
    ingest: Ingest<S>,
) -> std::io::Result<()> {
    let listener = TcpListener::bind(config.listen).await?;
    eprintln!("listening on {}", listener.local_addr()?);
    let state = Arc::new(State {
        config,
        ingest,
        permits: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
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
        let read_timeout = read_timeout(&state);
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
    let received = now_nanos();
    if request.uri().path() != "/v1/logs" {
        return refusal(StatusCode::NOT_FOUND, 5, "unknown path");
    }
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
    let Ok(_permit) = Arc::clone(&state.permits).try_acquire_owned() else {
        return unavailable(14, "too many requests in flight", "1");
    };

    let records = {
        let collecting = Limited::new(request.into_body(), MAX_BODY_BYTES).collect();
        let body = match timeout(read_timeout(state), collecting).await {
            Ok(Ok(collected)) => collected.to_bytes(),
            Ok(Err(err)) if err.is::<LengthLimitError>() => return too_large(),
            Ok(Err(err)) => return refusal(StatusCode::BAD_REQUEST, 3, &err.to_string()),
            Err(_) => return refusal(StatusCode::REQUEST_TIMEOUT, 4, "request body timed out"),
        };
        let decoded = match crate::decode(&body, gzip) {
            Ok(decoded) => decoded,
            Err(DecodeError::TooLarge) => return too_large(),
            Err(err) => return refusal(StatusCode::BAD_REQUEST, 3, &err.to_string()),
        };
        drop(body);
        match crate::into_records(decoded) {
            Ok(records) => records,
            Err(DecodeError::TooLarge) => return too_large(),
            Err(err) => return refusal(StatusCode::BAD_REQUEST, 3, &err.to_string()),
        }
    };
    ingest_reply(state.ingest.logs(records, received).await)
}

fn ingest_reply(result: Result<(), IngestError>) -> Reply {
    match result {
        Ok(()) => accepted(),
        Err(IngestError::TimestampOutOfRange) => refusal(
            StatusCode::BAD_REQUEST,
            3,
            "malformed payload: timestamp out of range",
        ),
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

    fn retry_after(reply: &Reply) -> &str {
        reply.headers()[RETRY_AFTER].to_str().unwrap()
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
}
