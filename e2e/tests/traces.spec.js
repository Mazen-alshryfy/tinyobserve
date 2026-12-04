import { expect, test } from "@playwright/test";
import { parkFirstJson } from "./park.js";
import { signIn } from "./sign-in.js";

test("a Traces search replaced by a newer one shows no stale error", async ({ page }) => {
  await parkFirstJson(page, "/api/traces/search");
  let calls = 0;
  await page.route("**/api/traces/search", (route) =>
    calls++ === 1 ? route.fulfill({ status: 500, json: { error: "boom" } }) : route.continue(),
  );
  await signIn(page, "/traces?service=e2e-no-such-service");
  await page.waitForFunction(() => window.parked.length === 1);
  await page.getByRole("button", { name: "Search", exact: true }).filter({ visible: true }).click();

  const empty = page.getByRole("heading", { name: "No traces found" }).filter({ visible: true });
  await expect(empty).toBeVisible();

  await page.evaluate(() => (window.release(), Promise.allSettled(window.parked)));
  await expect(page.getByRole("heading", { name: "The search did not work" }).filter({ visible: true })).toHaveCount(0);
  await expect(empty).toBeVisible();
});

test("a trace opened then replaced by another shows no stale error", async ({ page }) => {
  const trace = {
    trace_id: "b".repeat(32),
    start_unix_nano: "1700000000000000000",
    duration_nanos: "2000000",
    span_count: 1,
    error: false,
    root: { service: "checkout", name: "POST /pay" },
    incomplete: false,
    truncated: false,
    spans: [
      {
        trace_id: "b".repeat(32),
        span_id: "1".repeat(16),
        parent_span_id: "0".repeat(16),
        trace_state: "",
        flags: 0,
        name: "POST /pay",
        kind: 2,
        start_time_unix_nano: "1700000000000000000",
        end_time_unix_nano: "1700000000002000000",
        status_code: 0,
        status_message: "",
        attributes: {},
        events: [],
        links: [],
        resource_attributes: { "service.name": "checkout" },
      },
    ],
  };
  await parkFirstJson(page, "/api/traces/get");
  let calls = 0;
  await page.route("**/api/traces/get", (route) => {
    const call = calls++;
    if (call === 0) return route.continue();
    return call === 1 ? route.fulfill({ status: 500, json: { error: "boom" } }) : route.fulfill({ json: trace });
  });
  await signIn(page, "/traces#trace=" + "a".repeat(32));
  await page.waitForFunction(() => window.parked.length === 1);
  await page.evaluate(() => (location.hash = "trace=" + "b".repeat(32)));

  const title = page.getByRole("heading", { name: "POST /pay", level: 2 });
  await expect(title).toBeVisible();

  await page.evaluate(() => (window.release(), Promise.allSettled(window.parked)));
  await expect(page.getByRole("heading", { name: "Can't open the trace" })).toBeHidden();
  await expect(title).toBeVisible();
});
