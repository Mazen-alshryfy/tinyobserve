# Alert states are served on the API listener through a port that the binary injects

The API listener serves the Alert listing. `telemetry-api` declares an `Alerts` trait, like the `Assets` lookup of ADR 0004, and the binary implements it from the alert store and the live config with the `overview` function of the alerting crate. `telemetry-api` does not depend on `tinyobserve-alerting`.

1. **The port.** `Alerts::list` returns the JSON body, or a message that the server logs. A failure replies 500 `{"error":"alerts failed"}`, and a call that outlives `api.search_timeout_secs` replies 503.
2. **The endpoint.** `POST /api/alerts` follows ADR 0004: POST only, `Content-Type: application/json`, and the API token as a Bearer header or the session cookie. The ingest token is refused. The body is read and ignored. The reply carries `Cache-Control: no-store`.
3. **The reply.** Monitors are listed in config order. Each Alert has `group` (the stored key, not a display label), `state`, `since_unix_nano` (a decimal string like the other API timestamps; the time of the last change, or the creation time for an Alert created `ok`) and `notification_failed`. The last field is `true` when the latest change of the Alert has a Notification that failed for good after 24 hours. Alerts of a Monitor that is no longer in the config are hidden.
4. **Reloads.** The binary reads the config when the request arrives, so after a reload the listing follows the new config at once. The evaluator catches up on its next tick.

## Considered Options

- **An `alerting-api` crate with its own listener**: rejected. It needs a second address, a third copy of the auth plumbing, and it breaks the duplication rule of ADR 0003 point 4.
- **An `alerting-api` crate mounted into `telemetry-api`**: rejected. It makes one adapter depend on another, against ADR 0003 point 2.
- **`telemetry-api` depending on `tinyobserve-alerting`**: rejected. It ties a telemetry adapter to another context.
- **`GET`**: rejected. It would be the first GET that reads the cookie, outside the POST rule of ADR 0004.
