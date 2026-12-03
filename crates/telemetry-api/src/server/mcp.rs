use http_body_util::{BodyExt, Full};
use hyper::header::{AUTHORIZATION, HeaderValue, ORIGIN};
use hyper::{Method, Request, Response, StatusCode, body::Incoming};
use serde::Serialize;
use serde_json::{Map, Value, json};
use tinyobserve_telemetry::{LogStore, MetricStore, TraceStore};

use super::{
    Reply, State, error, get_metric_tags, get_trace, json, list_alerts, list_dashboards,
    list_metric_names, query_metrics, read_request, search_logs, search_traces, unauthorized,
};
use crate::Alerts;

const VERSIONS: [&str; 2] = ["2025-11-25", "2025-06-18"];
const TOOL: &str = "search_logs";
const LIST_MONITORS: &str = "list_monitors";
const LIST_DASHBOARDS: &str = "list_dashboards";
const METRIC_NAMES: &str = "list_metric_names";
const METRIC_TAGS: &str = "get_metric_tags";
const METRIC_QUERY: &str = "query_metrics";
const MAX_ID_BYTES: usize = 256;

const PARSE_ERROR: i32 = -32700;
const INVALID_REQUEST: i32 = -32600;
const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;

enum Message {
    Request {
        id: Value,
        method: String,
        params: Map<String, Value>,
    },
    Notification,
    Response,
}

enum Invalid {
    Json,
    Request,
}

#[derive(Serialize)]
struct Success<'a, T> {
    jsonrpc: &'static str,
    id: &'a Value,
    result: T,
}

#[derive(Serialize)]
struct ToolResult<'a> {
    content: [Text<'a>; 1],
    #[serde(rename = "isError")]
    is_error: bool,
}

#[derive(Serialize)]
struct Text<'a> {
    r#type: &'static str,
    text: &'a str,
}

pub(super) async fn handle<S: LogStore + MetricStore + TraceStore, L: Alerts>(
    state: &State<S>,
    alerts: &L,
    request: Request<Incoming>,
) -> Reply {
    if request.method() != Method::POST {
        return error(StatusCode::METHOD_NOT_ALLOWED, "use POST");
    }
    let headers = request.headers();
    if headers.contains_key(ORIGIN) {
        return error(StatusCode::FORBIDDEN, "origin not allowed");
    }
    if !state
        .config
        .accepts(headers.get(AUTHORIZATION).map(HeaderValue::as_bytes))
    {
        return unauthorized();
    }
    if let Some(version) = headers.get("mcp-protocol-version")
        && !VERSIONS.iter().any(|known| version == known)
    {
        return error(StatusCode::BAD_REQUEST, "unsupported MCP-Protocol-Version");
    }
    let (body, _permit) = match read_request(state, request).await {
        Ok(read) => read,
        Err(reply) => return reply,
    };
    match parse_message(&body) {
        Err(Invalid::Json) => failure(
            StatusCode::BAD_REQUEST,
            &Value::Null,
            PARSE_ERROR,
            "parse error",
        ),
        Err(Invalid::Request) => failure(
            StatusCode::BAD_REQUEST,
            &Value::Null,
            INVALID_REQUEST,
            "invalid request",
        ),
        Ok(Message::Notification | Message::Response) => {
            let mut reply = Response::new(Full::default());
            *reply.status_mut() = StatusCode::ACCEPTED;
            reply
        }
        Ok(Message::Request { id, method, params }) => {
            dispatch(state, alerts, &id, &method, params).await
        }
    }
}

fn valid_id(id: &Value) -> bool {
    match id {
        Value::String(text) => text.len() <= MAX_ID_BYTES,
        Value::Number(number) => number.is_i64() || number.is_u64(),
        _ => false,
    }
}

fn parse_message(body: &[u8]) -> Result<Message, Invalid> {
    let value: Value = serde_json::from_slice(body).map_err(|_| Invalid::Json)?;
    let Value::Object(mut object) = value else {
        return Err(Invalid::Request);
    };
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(Invalid::Request);
    }
    let id = object.remove("id");
    if id.as_ref().is_some_and(|id| !valid_id(id)) {
        return Err(Invalid::Request);
    }
    match object.remove("method") {
        None => {
            let outcomes = ["result", "error"]
                .iter()
                .filter(|key| object.contains_key(**key))
                .count();
            if id.is_some() && outcomes == 1 {
                Ok(Message::Response)
            } else {
                Err(Invalid::Request)
            }
        }
        Some(Value::String(method)) => {
            let params = match object.remove("params") {
                None => Map::new(),
                Some(Value::Object(params)) => params,
                Some(_) => return Err(Invalid::Request),
            };
            Ok(match id {
                Some(id) => Message::Request { id, method, params },
                None => Message::Notification,
            })
        }
        Some(_) => Err(Invalid::Request),
    }
}

fn negotiate(requested: &str) -> &'static str {
    VERSIONS
        .into_iter()
        .find(|known| *known == requested)
        .unwrap_or(VERSIONS[0])
}

fn success<T: Serialize>(id: &Value, result: T) -> Reply {
    let body = serde_json::to_vec(&Success {
        jsonrpc: "2.0",
        id,
        result,
    });
    json(StatusCode::OK, body.unwrap_or_default())
}

fn failure(status: StatusCode, id: &Value, code: i32, message: &str) -> Reply {
    let body = json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}});
    json(status, body.to_string().into_bytes())
}

fn invalid_params(id: &Value, message: &str) -> Reply {
    failure(StatusCode::OK, id, INVALID_PARAMS, message)
}

async fn dispatch<S: LogStore + MetricStore + TraceStore, L: Alerts>(
    state: &State<S>,
    alerts: &L,
    id: &Value,
    method: &str,
    mut params: Map<String, Value>,
) -> Reply {
    match method {
        "initialize" => match params.get("protocolVersion").and_then(Value::as_str) {
            Some(requested) => success(
                id,
                json!({
                    "protocolVersion": negotiate(requested),
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "tinyobserve", "version": env!("CARGO_PKG_VERSION")},
                }),
            ),
            None => invalid_params(id, "protocolVersion must be a string"),
        },
        "ping" => success(id, json!({})),
        "tools/list" => success(
            id,
            json!({"tools": [tool(), traces_tool(), trace_tool(), metric_names_tool(), metric_tags_tool(), metric_query_tool(), list_monitors_tool(), list_dashboards_tool()]}),
        ),
        "tools/call" => {
            let name = params.remove("name");
            let arguments = match params.remove("arguments") {
                None => Map::new(),
                Some(Value::Object(arguments)) => arguments,
                Some(_) => return invalid_params(id, "arguments must be an object"),
            };
            let encoded = serde_json::to_vec(&arguments).unwrap_or_default();
            let reply = match name.as_ref().and_then(Value::as_str) {
                Some(TOOL) => search_logs(state, &encoded).await,
                Some("search_traces") => search_traces(state, &encoded).await,
                Some("get_trace") => get_trace(state, &encoded).await,
                Some(METRIC_NAMES) => list_metric_names(state, &encoded).await,
                Some(METRIC_TAGS) => get_metric_tags(state, &encoded).await,
                Some(METRIC_QUERY) => query_metrics(state, &encoded).await,
                Some(LIST_MONITORS) if arguments.is_empty() => list_alerts(state, alerts).await,
                Some(LIST_DASHBOARDS) if arguments.is_empty() => list_dashboards(state),
                Some(LIST_MONITORS | LIST_DASHBOARDS) => {
                    return invalid_params(id, "this tool takes no arguments");
                }
                _ => return invalid_params(id, "unknown tool"),
            };
            tool_result(id, reply).await
        }
        _ => failure(StatusCode::OK, id, METHOD_NOT_FOUND, "method not found"),
    }
}

async fn tool_result(id: &Value, reply: Reply) -> Reply {
    let is_error = reply.status() != StatusCode::OK;
    let Ok(collected) = reply.into_body().collect().await;
    let body = collected.to_bytes();
    let text = String::from_utf8_lossy(&body);
    success(
        id,
        ToolResult {
            content: [Text {
                r#type: "text",
                text: &text,
            }],
            is_error,
        },
    )
}

fn list_monitors_tool() -> Value {
    json!({
        "name": LIST_MONITORS,
        "description": "List the Monitors with the current state of each Alert (ok, firing or no_data). Returns the same data as the alerts page and the same response as POST /api/alerts.",
        "annotations": {"readOnlyHint": true},
        "inputSchema": {"type": "object", "additionalProperties": false, "properties": {}},
    })
}

fn list_dashboards_tool() -> Value {
    json!({
        "name": LIST_DASHBOARDS,
        "description": "List every Dashboard with its Panels and each Panel's query. Returns the same response as POST /api/dashboards, read live so it follows config reloads.",
        "annotations": {"readOnlyHint": true},
        "inputSchema": {"type": "object", "additionalProperties": false, "properties": {}},
    })
}

fn nanos_schema() -> Value {
    json!({"oneOf": [
        {"type": "integer", "minimum": 0},
        {"type": "string", "pattern": "^[0-9]+$"},
    ]})
}

fn tool() -> Value {
    let nanos = nanos_schema();
    json!({
        "name": TOOL,
        "description": "Search logs, newest first. Takes the same fields and returns the same response as POST /api/logs/search. Times are nanoseconds since the Unix epoch, as integers or decimal strings. Pass next_cursor back as cursor to read the next page. Models do not know the current time, so compute it.",
        "annotations": {"readOnlyHint": true},
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["start_unix_nano", "end_unix_nano"],
            "properties": {
                "start_unix_nano": nanos,
                "end_unix_nano": nanos,
                "service": {"type": ["string", "null"]},
                "text": {"type": ["string", "null"]},
                "min_severity": {"enum": ["trace", "debug", "info", "warn", "error", "fatal", null]},
                "attributes": {
                    "type": "object",
                    "additionalProperties": {"type": ["string", "number", "boolean"]},
                },
                "limit": {"type": ["integer", "null"], "minimum": 1},
                "cursor": {"type": ["string", "null"], "pattern": "^[0-9]+\\.[0-9]+$"},
            },
        },
    })
}

fn traces_tool() -> Value {
    let nanos = nanos_schema();
    let optional_nanos = json!({"oneOf": [
        {"type": "integer", "minimum": 0},
        {"type": "string", "pattern": "^[0-9]+$"},
        {"type": "null"},
    ]});
    json!({
        "name": "search_traces",
        "description": "Search traces, newest first. Takes the same fields and returns the same response as POST /api/traces/search. Times are nanoseconds since the Unix epoch, as integers or decimal strings. operation is the span name. Pass next_cursor back as cursor to read the next page. Models do not know the current time, so compute it.",
        "annotations": {"readOnlyHint": true},
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["start_unix_nano", "end_unix_nano"],
            "properties": {
                "start_unix_nano": nanos,
                "end_unix_nano": nanos,
                "service": {"type": ["string", "null"]},
                "operation": {"type": ["string", "null"]},
                "min_duration_nanos": optional_nanos,
                "attributes": {
                    "type": "object",
                    "additionalProperties": {"type": ["string", "number", "boolean"]},
                },
                "errors_only": {"type": "boolean"},
                "limit": {"type": ["integer", "null"], "minimum": 1},
                "cursor": {"type": ["string", "null"], "pattern": "^[0-9]+\\.[0-9]+$"},
            },
        },
    })
}

fn trace_tool() -> Value {
    json!({
        "name": "get_trace",
        "description": "Get one trace with every span. Takes the same fields and returns the same response as POST /api/traces/get.",
        "annotations": {"readOnlyHint": true},
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["trace_id"],
            "properties": {
                "trace_id": {"type": "string", "pattern": "^[0-9a-fA-F]{32}$"},
            },
        },
    })
}

fn metric_names_tool() -> Value {
    let nanos = nanos_schema();
    json!({
        "name": METRIC_NAMES,
        "description": "List the metric names seen in a time range. Takes the same fields and returns the same response as POST /api/metrics/names. Times are nanoseconds since the Unix epoch, as integers or decimal strings. Models do not know the current time, so compute it.",
        "annotations": {"readOnlyHint": true},
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["start_unix_nano", "end_unix_nano"],
            "properties": {"start_unix_nano": nanos, "end_unix_nano": nanos},
        },
    })
}

fn metric_tags_tool() -> Value {
    let nanos = nanos_schema();
    json!({
        "name": METRIC_TAGS,
        "description": "List the tags of one metric in a time range. Takes the same fields and returns the same response as POST /api/metrics/tags. Times are nanoseconds since the Unix epoch, as integers or decimal strings. Models do not know the current time, so compute it.",
        "annotations": {"readOnlyHint": true},
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["name", "start_unix_nano", "end_unix_nano"],
            "properties": {
                "name": {"type": "string"},
                "start_unix_nano": nanos,
                "end_unix_nano": nanos,
            },
        },
    })
}

fn metric_query_tool() -> Value {
    let nanos = nanos_schema();
    json!({
        "name": METRIC_QUERY,
        "description": "Query one metric as a time series. Takes the same fields and returns the same response as POST /api/metrics/query. Times and step_nanos are nanoseconds, as integers or decimal strings. Aggregation is a name such as p95, or {\"quantile\": 0.75} for any quantile from 0 to 1. Models do not know the current time, so compute it.",
        "annotations": {"readOnlyHint": true},
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["name", "start_unix_nano", "end_unix_nano", "step_nanos", "aggregation"],
            "properties": {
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
                "attributes": {
                    "type": "object",
                    "additionalProperties": {"type": ["string", "number", "boolean"]},
                },
                "by": {"type": "array", "items": {"type": "string"}},
            },
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(body: &str) -> &'static str {
        match parse_message(body.as_bytes()) {
            Ok(Message::Request { .. }) => "request",
            Ok(Message::Notification) => "notification",
            Ok(Message::Response) => "response",
            Err(Invalid::Json) => "json",
            Err(Invalid::Request) => "invalid",
        }
    }

    #[test]
    fn messages_are_classified() {
        let long = format!(
            r#"{{"jsonrpc":"2.0","id":"{}","method":"ping"}}"#,
            "x".repeat(300)
        );
        let table = [
            (r#"{"jsonrpc":"2.0","id":"a","method":"ping"}"#, "request"),
            (r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#, "request"),
            (r#"{"jsonrpc":"2.0","method":"ping"}"#, "notification"),
            (r#"{"jsonrpc":"2.0","id":1,"result":{}}"#, "response"),
            (r#"{"jsonrpc":"2.0","id":1,"error":{}}"#, "response"),
            (
                r#"{"jsonrpc":"2.0","id":1,"result":{},"error":{}}"#,
                "invalid",
            ),
            (r#"{"jsonrpc":"2.0","id":1}"#, "invalid"),
            ("{nope", "json"),
            (r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#, "invalid"),
            (r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#, "invalid"),
            (r#"{"jsonrpc":"2.0","id":1,"method":5}"#, "invalid"),
            (r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#, "invalid"),
            (r#"{"jsonrpc":"2.0","id":1.5,"method":"ping"}"#, "invalid"),
            (
                r#"{"jsonrpc":"2.0","id":1,"method":"ping","params":[]}"#,
                "invalid",
            ),
            (&long, "invalid"),
        ];
        for (body, expected) in table {
            assert_eq!(kind(body), expected, "{body}");
        }
    }

    #[test]
    fn versions_are_negotiated() {
        assert_eq!(negotiate("2025-06-18"), "2025-06-18");
        assert_eq!(negotiate("1999-01-01"), "2025-11-25");
    }
}
