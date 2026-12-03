# Dashboards are defined in config and served by the query API

Amended by ADR 0021: Dashboards also live one per file in a `dashboards` directory, and the whole-config validation covers every file.

Dashboards live in the TOML config file under `[[dashboards]]`, like Monitors (ADR 0002). The `telemetry` core crate owns the section. There is no `dashboards` crate, because it would have no ports to justify one (ADR 0003).

1. **Panel Query.** A Panel Query uses the metric Monitor fields: `metric`, `aggregation`, `by` and `attributes`. It has no `step_secs`: the browser picks the step from the time range it shows.
2. **Panel kind.** `kind` is a required tag on each Panel. A Panel without it is a config error.
3. **Endpoint.** `POST /api/dashboards` lists the Dashboards. It follows ADR 0004: POST only, `Content-Type: application/json`, and the API token as a Bearer header or the session cookie. The Dashboards are encoded on each request from a live source, so a reload shows at once.
4. **Reload.** `SIGHUP` reloads the Dashboards with the Monitors (ADR 0002). The whole file is validated first. An invalid file keeps the previous Dashboards and Monitors and logs the setting that failed.

## Considered Options

- **A new `dashboards` crate**: rejected. It has no port yet, so it would only hold types and validation, which the core crate already does for other config.
- **`[[api.dashboards]]` owned by the API adapter**: rejected. It ties the definitions to one adapter and the Panel Query to the metric Monitor fields that the core owns.
- **An `Alerts`-style port injected by the binary** (ADR 0008): rejected. Dashboards are static config with no store or other context to read, so the port would add indirection for nothing.
- **A port for the live source**: rejected. The binary passes a `watch` receiver to the API, which is the seam the `Alerts` port would add without a trait.
