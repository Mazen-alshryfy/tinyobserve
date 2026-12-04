Browser and API tests. Test toolchain only, nothing here ships (ADR 0020, ADR 0026).

From the repository root, with only Docker installed:

    E2E_USER="$(id -u):$(id -g)" docker compose -f e2e/compose.yaml up --build --exit-code-from playwright

This builds tinyobserve from the release Dockerfile, starts it, and runs the suite in the official Playwright image. The exit code is the suite's. Every browser test runs in Chromium and Firefox. The `collector` and `mcp` projects use no browser and run once (ADR 0028).

- `E2E_USER` keeps node_modules and test-results owned by you. Compose cannot run `id` itself.
- `--build` rebuilds the image, so an edit to the source or to crates/telemetry-ui/assets is picked up.
- The Playwright image tag in compose.yaml must match `@playwright/test` in package.json. CI checks it. Bump both together.

Clean up with the same prefix, because Compose reads `E2E_USER` for every command:

    E2E_USER="$(id -u):$(id -g)" docker compose -f e2e/compose.yaml down

To run stacks from several worktrees at once, add `-p <name>` after `docker compose`, for example `-p e2e-$(basename "$PWD")`. Nothing is published on the host, so the stacks do not collide on ports.

tinyobserve is reachable only on the Compose network, at http://tinyobserve:18080. Its data directory is a tmpfs, so each run starts empty. The first test seeds it over OTLP, and the Collector sends its Batches at startup.

The `collector` service runs a pinned OpenTelemetry Collector (contrib). It reads collector/batches.json, one OTLP JSON request per line, and exports it over OTLP/HTTP protobuf with gzip. tests/collector.spec.js reads each signal back through the query API, filtered on service.name `collector`.

- It is its own Playwright project and does not depend on the seed, so an ingest break still names the failing signal.
- The fixture has no timestamps on purpose: tinyobserve stamps the receive time.
- To test a newer Collector, bump the image tag in compose.yaml.

tests/mcp.spec.js runs the pinned MCP Inspector CLI from the `playwright` service against /mcp. It checks each tool's input schema and each call's arguments against it with the pinned Ajv (JSON Schema 2020-12), then lists and calls every tool on the seeded data. Each test is named after its tool.

- To bump the Inspector or Ajv, change the exact versions in package.json and regenerate package-lock.json in the Playwright image.
- config.toml declares one Monitor, `e2e-quiet`, with no Connector, so list_monitors has something to return.
