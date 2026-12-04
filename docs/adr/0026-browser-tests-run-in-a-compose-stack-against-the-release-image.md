# Browser tests run in a compose stack against the release image

Amends points 1 and 3 of ADR 0020. The browser tests no longer run against host-built binaries, and the seed is no longer a Rust example.

Note: the stack now has a third service, `collector`, a pinned OpenTelemetry Collector that sends logs, metrics and traces to tinyobserve for e2e/tests/collector.spec.js (story #337). It joins as point 3 describes and keeps the one command.

Note: the MCP Inspector named in point 3 is not a service. A one-shot container would abort `up --exit-code-from` for the reason point 2 gives, so e2e/tests/mcp.spec.js runs the pinned Inspector CLI inside `playwright` against /mcp (story #338).

One command runs the suite locally and in CI: `E2E_USER="$(id -u):$(id -g)" docker compose -f e2e/compose.yaml up --build --exit-code-from playwright`.

1. **One stack.** `e2e/compose.yaml` holds two services. `tinyobserve` is built from the release Dockerfile, on its builder path. It is a build from source, not the bytes of the release job. `playwright` runs Playwright Test in the official image. The image tag is pinned to the `@playwright/test` version, and CI checks that they match.
2. **Seeding in the suite.** The first test polls read-only probes until tinyobserve answers. It then posts each OTLP Batch once, through the real ingest path, and requires 200 with an empty body. An empty body means the whole Batch was accepted. A separate seed service is not used, because `up --exit-code-from` aborts the stack when any container exits.
3. **The default network.** The services share the Compose default network, and Playwright reaches tinyobserve by its service name. The e2e config listens on `0.0.0.0` and no port is published on the host. Later services, such as a Collector or the MCP Inspector, join the same way.
4. **Fresh data.** The data directory is a tmpfs, so every start begins empty.

Consequences:

- Every CI run compiles the release workspace in the Alpine builder, with no layer cache. The duration is still to be measured.
- Contributors need Docker only. They need no Rust toolchain, and the host glibc no longer matters.
- Every `docker compose` command for this file needs `E2E_USER`, because Compose interpolates it for all commands.
- The suite sees the same binary layout, user and config path as an installed container.

## Considered Options

- **A one-shot seed service**: rejected. When it exits, `up --exit-code-from` aborts the stack.
- **A seed build stage and a derived Playwright image**: rejected. It adds an image to build and keep in step, and the suite can already post Batches itself.
- **Host-built binaries run in the Playwright image**: rejected. The host glibc can be newer than the image, so a binary can fail to start.
- **Playwright sharing the network namespace of tinyobserve**: rejected. Services would depend on each other's lifecycle, and later services could not reach tinyobserve by name.
