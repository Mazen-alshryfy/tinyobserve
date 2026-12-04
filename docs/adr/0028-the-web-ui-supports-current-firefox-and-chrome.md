# The web UI supports current Firefox and Chrome

Amends ADR 0020: the browser tests are no longer limited to Chromium.

The web UI supports the current stable Firefox and Chrome. Safari and mobile browser engines are not supported: they are not tested and no fix is promised (decision on #311).

1. **Policy and CI.** The policy names the products, Chrome and Firefox. CI runs Playwright's Chromium build and its Firefox build, from the official image in the compose stack (ADR 0026).
2. **Feature floor.** The floor comes from the APIs the UI uses. Exact large integers read the source text in the `JSON.parse` reviver, which needs Chrome 114 or Firefox 135. Without it, a Tag value that is an integer beyond 2^53 is shown as plain text and cannot be clicked to filter.
3. **Every browser test runs twice.** Each test that drives a browser runs in the Playwright projects `chromium` and `firefox`. The `collector` and `mcp` projects use only HTTP requests and the MCP Inspector CLI, never a browser, so they run once.
4. **One API for both engines.** A test that needs a browser API uses one that both engines offer, and is not limited to one engine. The listener test for #264 counts `mouseup` listeners with an init script, not a Chromium DevTools session.

Consequences:

- Browser tests take about twice as long. The suite takes about 1.4 minutes.
- A regression in Firefox only fails the `e2e` check, so it blocks the pull request.
- A change to the UI that needs a newer browser feature raises the floor in this ADR.

## Considered Options

- **A WebKit project**: rejected. Safari is out of scope.
- **Firefox on a schedule only**: rejected. A regression would not fail the pull request.
