# tinyobserve

Domain words are defined in CONTEXT.md. Use its capitalised terms in code, docs and commits. Decisions are in docs/adr/.

## Gate

These are the `check` job of .github/workflows/ci.yml, in order, plus the `shellcheck`, `coverage` and `e2e` jobs. ci.yml is the authority if they drift. Run all of them before handing off.

```
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo build --workspace --locked
cargo test --workspace --locked
cargo clippy -p tinyobserve --no-default-features --all-targets --locked -- -D warnings
cargo build -p tinyobserve --no-default-features --locked
cargo test -p tinyobserve --no-default-features --locked
cargo clippy -p tinyobserve --features fault-injection --all-targets --locked -- -D warnings
cargo test -p tinyobserve --features fault-injection --locked --test ingest --test alerting
cargo build -p tinyobserve --release --features fault-injection --locked
docker run --rm -v "$PWD:/mnt:ro" -w /mnt koalaman/shellcheck:v0.12.0 scripts/*.sh
docker run --rm -v "$PWD:/repo:ro" -w /repo rhysd/actionlint:1.7.12
scripts/coverage.sh
E2E_USER="$(id -u):$(id -g)" docker compose -f e2e/compose.yaml up --build --exit-code-from playwright
```

The two `docker run` lines run the shellcheck job and lint the workflows in their upstream images, so neither tool needs installing.

The `coverage` job fails when workspace line coverage drops below `floor` in scripts/coverage.sh, and prints both values. The floor only goes up: raise it when coverage rises, never lower it to let a change pass. One-time local setup: `rustup component add llvm-tools` and `cargo install --locked cargo-llvm-cov@0.9.0`; the script also needs `jq`.

The `docker compose` line builds tinyobserve from the release Dockerfile and runs the browser tests, so it needs only Docker.

`ui` is the default feature and serves the web UI. Cfg-gated code must pass with default features, `--no-default-features` and `fault-injection`.

## CI-only jobs

- ci.yml `e2e` runs Playwright in the official image against tinyobserve built from the release Dockerfile. Locally and in CI it is the compose command in the Gate (ADR 0020, ADR 0026). Tests live in e2e/tests/.
- A change to OTLP ingestion must keep e2e/tests/collector.spec.js passing. In the e2e stack a pinned OpenTelemetry Collector sends logs, metrics and traces to tinyobserve, and the spec reads each back through the query API. Run it with the `docker compose` line of the Gate.
- A change to the MCP server must keep e2e/tests/mcp.spec.js passing. In the e2e stack the spec runs a pinned MCP Inspector CLI against /mcp, checks each tool's input schema and call arguments with a pinned Ajv, then lists the tools and calls each one on seeded data. Run it with the `docker compose` line of the Gate.
- To update a PR that is behind main, run `gh pr update-branch <number>`. GitHub signs that merge commit, so it meets the signed-commit rule. It cannot resolve conflicts: then rebase the branch on origin/main, keep every commit signed, and push with `git push --force-with-lease=<branch>:<expected sha>`, so the history stays linear.
- release.yml jobs run on pull requests that touch Dockerfile, deploy/, crates/, Cargo files or the workflow itself. They cannot run locally: `build` step "Smoke test under systemd", `smoke-deb` step "Install, upgrade, remove and purge", `image` step "Smoke test the container and the Compose example".

## Reload and startup changes

- A change to reload or startup behaviour needs a smoke test that proves the running service applied it: InvocationID unchanged (`systemctl show -p InvocationID --value tinyobserve`), the new content served, the journal line asserted. `--check` passing is not enough.
- Add it to release.yml `smoke-deb`. Copy the block "Reload applies [alerting] without a restart", or for a rejected reload the block "A reload that fails the config check is refused and the old dashboards stay".
- In-process coverage: crates/tinyobserve/tests/config.rs (for example `sighup_reloads_alerting_and_keeps_it_on_error`) and the `hangup`, `reload` and `signal` helpers in crates/tinyobserve/tests/alerting.rs.
- release.yml and docs/install.md quote log lines exactly. Grep both when you change a log line's text.

## Architecture

- Domain crates (telemetry, alerting) do no network or disk I/O and only declare ports. Adapters never depend on each other. Only the tinyobserve binary wires adapters to ports (0003).
- A context may use another context's domain, never its adapters (0003).
- Port futures are `+ Send`. Use cases are generic over ports, with no `dyn` (0003).
- Domain and adapter crates use typed `thiserror` errors. Only the binary uses `anyhow` (0003).
- OTLP and prost types stay in telemetry-otlp (0003).
- telemetry-api never depends on telemetry-ui or alerting. The binary injects them (0004, 0008).
- A Batch gets 200 only after its transaction commits. A dead storage thread ends the process (0010). A retried Batch is stored once (0016).
- Alert changes reach Connectors only through the notifications outbox (0013).
- Self-metrics go straight to the MetricStore (0014).
- Retention deletes whole day files (0011).
- Reload applies only `[alerting]` and `[[dashboards]]`. An invalid file keeps the running config (0002, 0024).
- A new decision is the next numbered ADR. Amend an old one with a line "Amended by ADR NNNN: ..." under its title.
- A fact that drifted with no new decision, such as a quoted log line, gets a line "Note: ..." under the title, as ADR 0024 does.

## Web UI

- crates/telemetry-ui holds static HTML, CSS and JS: no build step, no third-party host.
- `assets_stay_within_budget` enforces size caps and `assets_use_no_inline_style` forbids `style=`. Run them with `cargo test -p tinyobserve-telemetry-ui`.
- uplot.js is vendored with hashes in crates/telemetry-ui/VENDORED.md. Leave it unedited.
- A change to the assets adds or updates an e2e test that fails without it (ADR 0020), and the PR's Validation names that test.
- A design review drives the running app through the Playwright browser tools, which run in a container with host networking, so the app must be reachable on localhost.

## Commits

- Conventional Commits: `type(scope): lowercase imperative summary`, with types feat, fix, test, docs, refactor, ci, chore.
- PR bodies have the sections `## Problem`, `## Behaviour` and `## Validation`.
- A change operators must act on when they upgrade carries a `BREAKING CHANGE:` footer. That footer appears in the release notes, which git-cliff generates from `cliff.toml`.
- Every commit is signed. Never pass `--no-gpg-sign`. Check signatures with `gh api repos/jdrouet/tinyobserve/commits/<sha> --jq .commit.verification.verified`; local verification has no allowed-signers file.
- To push to a contributor's fork, use `git push --force-with-lease=<branch>:<expected sha>`. The bare form fails, because the fork remote has no tracking ref.
