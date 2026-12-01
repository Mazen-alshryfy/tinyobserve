# The web UI signs in with an HttpOnly cookie that carries the API token, protected by SameSite and a JSON content type

The API listener serves the web UI and keeps the cookie that signs a browser in. There is no session store: the cookie is the token. CSRF is stopped by `SameSite=Strict` and by requiring `Content-Type: application/json` on the endpoints that read the cookie.

1. **Serving the UI.** The API listener serves the assets from a lookup function that the binary injects (see ADR 0003). The UI is the cargo feature `ui`, on by default. `telemetry-api` never depends on `telemetry-ui`. Assets are an exact allowlist of paths and need no auth.
2. **The cookie.** `tinyobserve_session=<hex(token)>; Path=/api; Max-Age=2592000; HttpOnly; SameSite=Strict`, plus `Secure` when the request carries `X-Forwarded-Proto: https` (compared case-insensitively). Logout clears the cookie with the same attributes.
   - **Hex.** Any valid token is then valid cookie syntax, whatever characters it contains.
   - **`Path=/api`.** The browser sends the cookie only to the API, never with asset requests.
   - **`Secure` from `X-Forwarded-Proto`.** tinyobserve has no TLS, and plain HTTP on a LAN must work, where a `Secure` cookie would not be stored. A forged header only adds `Secure` to the forger's own cookie. Behind a reverse proxy, the proxy must set `X-Forwarded-Proto`. The standard `Forwarded` header is not parsed.
3. **Strict parsing.** The request must carry exactly one cookie with that name, and its value must be even-length ASCII hex. Otherwise the cookie is treated as absent. A valid `Authorization: Bearer` header takes precedence, and the cookie is used only when no valid Bearer header is present.
4. **No session store.** Revoking access means removing the token from `api.tokens`. A stolen cookie is as powerful as the token itself. Bearer, cookie and login all use the same constant-time token check.
5. **CSRF.** The cookie is `SameSite=Strict`. The POST endpoints that read the cookie (log search, metric queries, metric names, trace search, trace lookup, the Alert listing and login) require `Content-Type: application/json`, so a cross-origin page needs a CORS preflight, and the server never sends `Access-Control-*` headers. `DELETE` is always preflighted. This relies on browsers enforcing preflight. A future handler that accepts form bodies would reopen CSRF.
6. **Response headers.** Every response of the API endpoints (logs, metrics, traces, alerts and session) carries `Cache-Control: no-store`. Assets carry `Cache-Control: no-cache`, `X-Content-Type-Options: nosniff` and a CSP of `default-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'`.
7. **XSS.** The UI renders log data only with `textContent` and `createElement`, never through an HTML parsing sink.

## Considered Options

- **Origin or Host check for CSRF**: rejected. It breaks behind proxies that rewrite these headers.
- **A custom request header for CSRF**: rejected. It adds nothing over the JSON content type, which already forces a preflight.
- **A server-side session store**: rejected. It adds state and expiry rules for no gain, since a stolen cookie works either way.
- **The token in `localStorage`**: rejected. Any script on the page could read it.
- **A global login throttle**: rejected. Bearer on search is the same guessing oracle, and a global throttle lets an attacker lock out the operator. Tokens must be long random strings instead.
- **A per-IP login throttle**: rejected for the same oracle reason, and the client IP is unreliable behind a proxy.
- **An `api.secure_cookie` config key**: rejected. `X-Forwarded-Proto` already covers both setups without a key to forget.
- **`Path=/`**: rejected. The cookie would travel with every asset request for no reason.
