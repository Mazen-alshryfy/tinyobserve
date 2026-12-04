# Browser tests run Playwright from an e2e directory

Amended by ADR 0026: the suite runs in a compose stack against the release image, and seeds over OTLP from the suite.

Amended by ADR 0028: Firefox is installed too, and every browser test runs in Chromium and Firefox.

The UI is tested in a real browser with Playwright. The tests live in `e2e/`, outside the Cargo workspace, and run in their own CI job.

1. **Toolchain.** `@playwright/test` is pinned to an exact version with a lockfile. Only the chromium headless shell is installed. One CI job, `e2e`, runs the suite. It is separate from the `check` matrix.
2. **Test toolchain only.** Nothing in `e2e/` is compiled into, served by or shipped with the binary, the image or the .deb. The Docker context is an allowlist and the deb assets are explicit. The no-build-step rule for the shipped UI (`docs/design/README.md`, #7) still holds: the binary embeds every asset and loads nothing from another host.
3. **Seeding.** `crates/tinyobserve/examples/seed.rs` posts OTLP protobuf to a running server, so the data takes the real ingest path. Every timestamp is relative to the current time, so the data stays inside the default time ranges.
4. **Selectors.** Tests use only roles, labels and visible text. Together they are the contract for the Svelte rebuild (#87): the rebuilt UI must pass them unchanged, or with selector-only edits.
5. **CI.** The `e2e` job is a normal pull request check. Branch protection is not changed.

## Costs

- Node and npm are needed in CI and by contributors who run the suite.
- Each run downloads about 100 MB of browser (cached) and installs the system packages it needs.
- One pinned package needs updates.
- The tests depend on the UI copy, so a wording change can break them.

## Considered Options

- **Node only, with `node:test` and the DevTools protocol by hand**: rejected. It is more code and has no auto-waiting.
- **Rust headless-browser crates** (`chromiumoxide`, `headless_chrome`, `fantoccini` with chromedriver): rejected. They keep one toolchain, but they add heavy async dependencies to the workspace lockfile and to the `check` build, and their locators are weaker.
- **Puppeteer**: rejected. It has no built-in role or label locators.
- **Cypress**: rejected. It is heavier and runs on Electron.
- **JSON seeding or a fixture data directory**: rejected. Both skip the ingest path, and the SQLite layout can drift from the fixture.
