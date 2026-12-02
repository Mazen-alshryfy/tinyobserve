# The code is split into a core and adapters, one crate per domain and per adapter

The code follows a hexagonal layout. Domain crates are the core: they own the rules, do no network or disk access, and only declare ports. Adapter crates implement or call those ports, and one binary wires everything together.

The ports and their adapters:

- **ingest**: OTLP/HTTP now, OTLP/gRPC later.
- **query**: the JSON API and the web UI.
- **storage**: SQLite now, our own append-only engine later (see ADR 0001).
- **notifications**: ntfy and webhook (v1).

1. **The core owns its data types.** Plain value and attribute types follow the OpenTelemetry data model and have no `prost` derives. OTLP wire types stay in the OTLP adapter, which translates by moving the data, not copying it.
2. **Crates.** One per domain, one per adapter, one binary. Adapters never depend on each other, and only the binary wires adapters to ports. Optional adapters are cargo features of the binary. The compiler then enforces that the core imports no adapter and that adapters cannot see each other. Incremental builds stay fast because changing one adapter does not rebuild the others, and the bundled C build of `rusqlite` stays isolated.
3. **A domain is a bounded context, not a Signal.** The contexts are `telemetry` (v0), `alerting` (v1), and `dashboards` only if it gains its own ports and vocabulary. Logs, metrics and traces are variants inside `telemetry`. Adapters belong to a context: `telemetry-otlp`, `telemetry-sqlite`, `telemetry-api`, `telemetry-ui`, `alerting-ntfy`, `alerting-sqlite`, `alerting-webhook`. A context may depend on the domain of another, never on its adapters: `alerting` uses the `telemetry` query types (`MetricQuery`, `Aggregation`, `Query`, `Severity`, `LogCountQuery`, `LogCount`, `AnyValue`, `KeyValue`, `QueryError`), the `MetricStore` and `LogStore` ports and the `Search` use case.
4. **One listener per inbound adapter.** The ingest and query adapters listen on separate addresses, with separate limits and exposure. The UI crate exposes an asset lookup function that the binary hands to the API server. Shared HTTP plumbing is duplicated until a third copy would appear.
5. **Async ports in the core.** Ports are declared as `fn ...(...) -> impl Future<Output = ...> + Send` (async fn in traits, Rust 1.75+). The core has no runtime dependency. Use cases are generic over ports, with no `dyn`. Each storage adapter owns its own concurrency; the SQLite adapter owns the single writer thread.
6. **Config.** Each crate owns its config section: `[telemetry]` for domain rules such as Retention, `[ingest]`, `[api]`, `[storage]`, `[alerting]`. The binary composes the sections and refuses unknown ones.
7. **Errors.** Domain and adapter crates use typed `thiserror` errors, and only the binary uses `anyhow`. Ports return the domain's error type. A typed domain error may hold the adapter's cause as a `#[source]` field of type `Box<dyn Error + Send + Sync>`, because the domain cannot name the adapter's error type. A port never returns a bare `Box<dyn Error>`.
8. **Layout.** Crates live in `crates/<name>/`, with package names prefixed `tinyobserve-` (for example `tinyobserve-telemetry-sqlite`). The binary package is `tinyobserve`.

## Considered Options

- **Reuse OTLP types in the core**: rejected. It ties the domain to the wire format and to `prost`.
- **One domain per Signal**: rejected. It would mean about 12 adapter crates.
- **A single listener in the binary**: rejected. Ingest and query could not have separate limits and exposure.
- **A shared `http` crate**: rejected for now. Two copies of the plumbing cost less than a premature abstraction.
- **One crate with modules**: rejected. The compiler could not enforce the boundaries between core and adapters, and any change would rebuild everything, including the bundled C build of `rusqlite`.
