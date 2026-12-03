# MCP is served at /mcp by hand-written JSON-RPC

Amended by story #210: the endpoint has three read-only tools, `search_logs`, `search_traces` and `get_trace`, instead of one.

An MCP client can search logs and read traces through `POST /mcp`. The API adapter handles the JSON-RPC messages itself on the existing hyper handler. No dependency is added.

1. **Endpoint.** `POST /mcp` uses the streamable HTTP transport with single `application/json` replies. There is no SSE stream and there are no sessions: the server is stateless. `GET` and `DELETE` get 405.
2. **Auth.** Only the API token as a Bearer header is accepted. The UI session cookie is refused on purpose, so a browser that holds a session cannot reach `/mcp`. After the token check, the request goes through the same permit, 64 KiB body cap and timeouts as the other API endpoints. An unauthenticated request gets 401 before its body is read.
3. **Origin.** A request with any `Origin` header gets 403, before auth and before the body is read. Non-browser MCP clients send no `Origin`. Browser-based clients, such as a web inspector, are refused on purpose. This covers the MCP requirement to defend against DNS rebinding without an allowlist.
4. **Protocol version.** The supported versions are `2025-11-25` and `2025-06-18`. On `initialize`, the server echoes the `protocolVersion` of the client when it is supported, and answers `2025-11-25` otherwise. An `MCP-Protocol-Version` header with another value gets 400. A request without the header is accepted and behaves as `2025-03-26`: the server is stateless and has tools whose behaviour is the same in every version.
5. **Messages.** A message is a request, a notification or a response. A request gets a 200 JSON-RPC reply with its `id` echoed. A notification or a response gets 202 with an empty body. Invalid JSON gets 400 with code -32700. An invalid message gets 400 with code -32600 and a null `id`: a non-object (so a batch is refused), a `jsonrpc` other than `"2.0"`, an `id` that is null, fractional or a string longer than 256 bytes, `params` that is not an object, or a message that is neither a request nor a valid response. The methods are `initialize`, `ping`, `tools/list` and `tools/call`. Any other method gets a -32601 error.
6. **Read-only tools.** `search_logs`, `search_traces` and `get_trace` are read-only. The input of each is the body of its REST endpoint (`POST /api/logs/search`, `POST /api/traces/search` and `POST /api/traces/get`), with the same fields. The result is one text content item holding the REST response body byte for byte, so the `MAX_RESPONSE_BYTES` cap applies to it. Every non-200 answer, including 400, 404, 500 and 503, becomes a 200 JSON-RPC result with `isError` true and the REST error JSON as text. An unknown tool name, or `arguments` that is not an object, is a -32602 error.
7. **Memory.** JSON escaping can double the text, because only the quote and the backslash grow. So the HTTP reply is at most twice `MAX_RESPONSE_BYTES`, plus the envelope and the echoed `id`, which is limited to 256 bytes. The transient memory of one call is the REST body plus its escaped copy. As for REST, the permit is released once the reply is built, so slow clients can hold finished replies. This is not a hard bound.
8. **No config key.** `/mcp` is always on and has no setting. It is guarded by the API token, as the other API endpoints are.

## Considered Options

- **The `rmcp` crate**: rejected. It pulls `futures`, `tokio-util`, `tracing`, `indexmap`, `jiff` and `sha2` 0.11 next to the pinned 0.10. With the server and streamable HTTP features it adds `schemars`, `uuid`, `rand`, `tower-service` and `sse-stream`, and it runs a worker per session. This is a lot to serve five methods.
- **SSE and sessions**: rejected. The tools answer in one reply and keep no state, so a stream or a session id has nothing to carry.
- **An Origin allowlist**: rejected. It needs a config key, and it breaks behind a reverse proxy that rewrites the host, as in ADR 0004.
- **Accepting the session cookie**: rejected. A browser sends the cookie on its own, so it would open `/mcp` to any page that can reach the server.
- **A `bearer_only` flag on `read_request`**: rejected. It touches the 7 callers of `read_request` for one endpoint.
- **A config toggle or a separate listener**: rejected. The token already guards the endpoint, and a second switch or port is more to configure for no gain.
