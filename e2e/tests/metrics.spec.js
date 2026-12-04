import { expect, test } from "@playwright/test";
import { parkFirstJson } from "./park.js";
import { signIn } from "./sign-in.js";

test("show a metric's tags", async ({ page }) => {
  await signIn(page, "/metrics");
  await page.getByLabel("Metric", { exact: true }).fill("checkout.latency");
  await page.getByRole("button", { name: "Show chart" }).click();

  const tags = page.getByRole("region", { name: "Tags" });
  await expect(tags).toContainText("2 Series of checkout.latency in this time range");
  await expect(tags).toContainText("deployment.environment");
  await expect(tags).toContainText("http.route");
});

test("list metrics with their Series count", async ({ page }) => {
  await signIn(page, "/metrics");
  await page.getByText(/metrics in this time range/).click();
  await page.getByLabel("Sort by").selectOption("series");
  await expect(page.getByRole("row", { name: "queue.depth 9" })).toBeVisible();
  await expect(page.getByRole("row", { name: "checkout.latency 2" })).toBeVisible();
});

test("filter the chart by a tag value", async ({ page }) => {
  await signIn(page, "/metrics");
  await page.getByLabel("Metric", { exact: true }).fill("checkout.latency");
  await page.getByLabel("Group by").fill("http.route");
  await page.getByRole("button", { name: "Show chart" }).click();
  const tags = page.getByRole("region", { name: "Tags" });
  await expect(tags).toContainText("2 Series of checkout.latency");
  await expect(page.getByRole("status").first()).toContainText("2 lines,");

  await tags.getByText("http.route", { exact: true }).click();
  const pay = tags.getByRole("button", { name: "Show only http.route=/pay" });
  await pay.click();
  await expect(page.getByLabel("Attributes")).toHaveValue('http.route="/pay"');
  await expect(page.getByRole("status").first()).toContainText("1 line,");
  await expect(pay).toHaveAttribute("aria-pressed", "true");
  await expect.poll(() => new URL(page.url()).searchParams.getAll("attr")).toEqual(['http.route="/pay"']);

  await pay.click();
  await expect(page.getByLabel("Attributes")).toHaveValue("");
  await expect(page.getByRole("status").first()).toContainText("2 lines,");
  await expect.poll(() => new URL(page.url()).searchParams.getAll("attr")).toEqual([]);
  await expect(page.locator("#attributes-hint")).toContainText('Quote a key that contains =, for example "flag=checkout.v2"=on.');
});

test("restore the URL and cap the lines", async ({ page }) => {
  await signIn(page, "/metrics");
  await page.goto("/metrics?range=1h&name=queue.depth&agg=max&by=queue");
  await expect(page.getByLabel("Metric", { exact: true })).toHaveValue("queue.depth");
  await expect(page.getByLabel("Group by")).toHaveValue("queue");
  await expect(page.getByLabel("Aggregation")).toHaveValue("max");
  await expect(page.getByRole("status").first()).toContainText("Showing 8 of 9 lines");

  const chart = page.getByRole("img", { name: /Chart of queue\.depth/ });
  await chart.hover({ position: { x: 200, y: 60 } });
  await expect(page.getByText(/^At \d{2}:\d{2}/)).toBeVisible();

  await page.getByText("1 more line").click();
  const extra = page.getByRole("checkbox", { name: /^queue=q1 / });
  await extra.click();
  await expect(page.getByRole("status").first()).toContainText(
    "Up to 8 lines at once. Uncheck one first.",
  );
  await expect(extra).not.toBeChecked();
});

test("a chart redrawn mid-press leaves no mouseup listener behind", async ({ page }) => {
  // Counts document mouseup listeners added through addEventListener (no once/AbortSignal
  // tracking; uPlot uses neither).
  await page.addInitScript(() => {
    const live = new Map();
    const capture = (o) => (typeof o === "boolean" ? o : !!o?.capture);
    const { addEventListener: add, removeEventListener: remove } = EventTarget.prototype;
    EventTarget.prototype.addEventListener = function (type, cb, opts) {
      add.apply(this, arguments);
      if (this === document && type === "mouseup" && cb) {
        if (!live.has(cb)) live.set(cb, new Set());
        live.get(cb).add(capture(opts));
      }
    };
    EventTarget.prototype.removeEventListener = function (type, cb, opts) {
      remove.apply(this, arguments);
      if (this === document && type === "mouseup" && cb && live.has(cb)) {
        live.get(cb).delete(capture(opts));
        if (!live.get(cb).size) live.delete(cb);
      }
    };
    window.mouseups = () => [...live.values()].reduce((n, s) => n + s.size, 0);
  });
  await signIn(page, "/metrics");
  await page.goto("/metrics?range=1h&name=queue.depth&agg=max&by=queue");
  const chart = page.getByRole("img", { name: /Chart of queue\.depth/ });
  await expect(chart).toBeVisible();

  const mouseups = () => page.evaluate(() => window.mouseups());

  const before = await mouseups();
  await chart.hover({ position: { x: 200, y: 60 } });
  await page.mouse.down();
  await expect.poll(mouseups).toBe(before + 1);

  await page.getByText("Show data as a table").press("Enter");
  await expect(page.getByRole("region", { name: "Data table" }).getByRole("table")).toBeVisible();
  await expect.poll(mouseups).toBe(before);
  await page.mouse.up();
  await expect.poll(mouseups).toBe(before);

  await chart.hover({ position: { x: 200, y: 60 } });
  await page.mouse.down();
  await expect.poll(mouseups).toBe(before + 1);
  await page.mouse.up();
  await expect.poll(mouseups).toBe(before);
});

test("chart a summary by quantile and rate", async ({ page }) => {
  await signIn(page, "/metrics");
  await page.getByText(/metrics in this time range/).click();
  await expect(page.getByRole("row", { name: "go_gc_duration_seconds 1" })).toBeVisible();

  await page.getByLabel("Metric", { exact: true }).fill("go_gc_duration_seconds");
  await page.getByLabel("Aggregation").selectOption("p95");
  await page.getByRole("button", { name: "Show chart" }).click();
  await expect(page.getByRole("region", { name: "Tags" })).toContainText("gc.phase");
  await expect(page.getByText("0.004 s").first()).toBeVisible();

  await page.getByLabel("Aggregation").selectOption("rate");
  await page.getByRole("button", { name: "Show chart" }).click();
  await expect(page.getByText("per second", { exact: true })).toBeVisible();
  await expect(page.getByText("s/s")).toHaveCount(0);
});

test("chart any quantile of a summary", async ({ page }) => {
  await signIn(page, "/metrics");
  await page.getByText(/metrics in this time range/).click();
  await expect(page.getByRole("row", { name: "go_gc_duration_seconds 1" })).toBeVisible();

  const show = page.getByRole("button", { name: "Show chart" });
  const quantile = page.getByLabel("Quantile", { exact: true });
  const range = page.getByText("Enter a quantile from 0 to 1");
  await page.getByLabel("Metric", { exact: true }).fill("go_gc_duration_seconds");
  await page.getByLabel("Aggregation").selectOption("quantile");
  await show.click();
  await expect(range).toBeVisible();

  await quantile.fill("0.75");
  await show.click();
  await expect(page.getByText("0.003 s").first()).toBeVisible();
  await expect.poll(() => new URL(page.url()).searchParams.get("agg")).toBe("quantile");
  await expect.poll(() => new URL(page.url()).searchParams.get("quantile")).toBe("0.75");

  await page.reload();
  await expect(page.getByLabel("Aggregation")).toHaveValue("quantile");
  await expect(quantile).toHaveValue("0.75");
  await expect(page.getByText("0.003 s").first()).toBeVisible();

  await quantile.fill("0.9");
  await show.click();
  await expect(
    page.getByText(/summary has no 0.9 quantile, it has 0.5, 0.75, 0.95, 0.99/),
  ).toBeVisible();

  await quantile.fill("2");
  await show.click();
  await expect(range).toBeVisible();

  await page.getByLabel("Aggregation").selectOption("p95");
  await expect(quantile).toBeHidden();
  await expect(page.locator("#quantile-error")).toBeHidden();
  await show.click();
  await expect(page.getByText("0.004 s").first()).toBeVisible();
  await expect.poll(() => new URL(page.url()).searchParams.has("quantile")).toBe(false);
});

test("a saved p95 URL still charts", async ({ page }) => {
  await signIn(page, "/metrics");
  await page.goto("/metrics?range=1h&name=go_gc_duration_seconds&agg=p95");
  await expect(page.getByLabel("Aggregation")).toHaveValue("p95");
  await expect(page.getByLabel("Quantile", { exact: true })).toBeHidden();
  await expect(page.getByText("0.004 s").first()).toBeVisible();
});

test("changing the Aggregation clears its error", async ({ page }) => {
  await signIn(page, "/metrics");
  await page.goto("/metrics?range=1h&name=go_gc_duration_seconds&agg=quantile&quantile=0.9");
  const agg = page.getByLabel("Aggregation");
  const error = page.getByText("summary has no 0.9 quantile, it has 0.5, 0.75, 0.95, 0.99");
  await expect(error).toBeVisible();
  await expect(agg).toHaveAttribute("aria-invalid", "true");
  await expect(agg).toHaveAttribute("aria-describedby", "agg-error");

  await agg.selectOption("p95");
  await expect(error).toBeHidden();
  await expect(agg).not.toHaveAttribute("aria-invalid");
  await expect(agg).not.toHaveAttribute("aria-describedby");
});

async function showChart(page, metric, by) {
  await signIn(page, "/metrics");
  await page.getByLabel("Metric", { exact: true }).fill(metric);
  await page.getByLabel("Group by").fill(by);
  await page.getByRole("button", { name: "Show chart" }).click();
  const tags = page.getByRole("region", { name: "Tags" });
  await expect(tags).toContainText(`Series of ${metric}`);
  return tags;
}

test("numeric Tags keep Int and Double apart", async ({ page }) => {
  const tags = await showChart(page, "checkout.ratio", "deployment.environment");
  const status = page.getByRole("status").first();
  await expect(status).toContainText("2 lines,");
  await tags.getByText("ratio", { exact: true }).click();
  const double = tags.getByRole("button", { name: "Show only ratio=1.0", exact: true });
  const int = tags.getByRole("button", { name: "Show only ratio=1", exact: true });

  await double.click();
  await expect(status).toContainText("1 line,");
  await expect(page.getByRole("checkbox", { name: /deployment\.environment=production/ })).toBeVisible();
  await expect(page.getByRole("checkbox", { name: /deployment\.environment=staging/ })).toHaveCount(0);

  await double.click();
  await expect(status).toContainText("2 lines,");
  await int.click();
  await expect(status).toContainText("1 line,");
  await expect(page.getByRole("checkbox", { name: /deployment\.environment=staging/ })).toBeVisible();
  await expect(page.getByRole("checkbox", { name: /deployment\.environment=production/ })).toHaveCount(0);
});

test("a Tag value above 2^53 filters exactly", async ({ page }) => {
  const tags = await showChart(page, "checkout.flagged", "flag=checkout.v2");
  await tags.getByText("order.id", { exact: true }).click();
  await tags.getByRole("button", { name: "Show only order.id=9007199254740993", exact: true }).click();
  await expect(page.getByRole("status").first()).toContainText("1 line,");
  await expect(page.getByRole("checkbox", { name: /flag=checkout\.v2=on/ })).toBeVisible();
  await expect(page.getByRole("checkbox", { name: /flag=checkout\.v2=off/ })).toHaveCount(0);
});

test("without JSON source text a rounded Tag value is not clickable", async ({ page }) => {
  await page.addInitScript(() => {
    const parse = JSON.parse;
    JSON.parse = function (text, reviver) {
      return parse.call(this, text, reviver && function (k, v) { return reviver.call(this, k, v); });
    };
  });
  const tags = await showChart(page, "checkout.flagged", "flag=checkout.v2");
  await tags.getByText("order.id", { exact: true }).click();
  await expect(tags.getByRole("cell", { name: "9007199254740992" }).first()).toBeVisible();
  await expect(tags.getByRole("button", { name: /Show only order\.id/ })).toHaveCount(0);
});

test("a Tag key that contains = is written quoted and filters the chart", async ({ page }) => {
  const tags = await showChart(page, "checkout.flagged", "flag=checkout.v2");
  const status = page.getByRole("status").first();
  await expect(status).toContainText("2 lines,");
  await tags.getByText("flag=checkout.v2", { exact: true }).click();
  const on = tags.getByRole("button", { name: "Show only flag=checkout.v2=on", exact: true });

  await on.click();
  await expect(page.getByLabel("Attributes")).toHaveValue('"flag=checkout.v2"="on"');
  await expect.poll(() => new URL(page.url()).searchParams.getAll("qattr")).toEqual(['"flag=checkout.v2"="on"']);
  await expect(status).toContainText("1 line,");
  await expect(page.getByRole("checkbox", { name: /flag=checkout\.v2=on/ })).toBeVisible();
  await expect(page.getByRole("checkbox", { name: /flag=checkout\.v2=off/ })).toHaveCount(0);
  await expect(on).toHaveAttribute("aria-pressed", "true");

  await on.click();
  await expect(page.getByLabel("Attributes")).toHaveValue("");
  await expect(status).toContainText("2 lines,");
});

test("a chart and tags load replaced by a newer one shows no stale error", async ({ page }) => {
  await parkFirstJson(page, "/api/metrics/query", "/api/metrics/tags");
  const calls = { query: 0, tags: 0 };
  for (const path of ["query", "tags"]) {
    await page.route(`**/api/metrics/${path}`, (route) =>
      calls[path]++ === 0 ? route.fulfill({ status: 500, json: { error: "boom" } }) : route.continue(),
    );
  }
  await signIn(page, "/metrics");
  await expect(page.getByText(/metrics in this time range/)).toBeVisible();
  await page.getByLabel("Metric", { exact: true }).fill("checkout.latency");
  await page.getByRole("button", { name: "Show chart" }).click();
  await page.waitForFunction(() => window.parked.length === 2);
  await page.getByRole("button", { name: "Show chart" }).click();

  const tags = page.getByRole("region", { name: "Tags" });
  const steps = page.getByRole("status").filter({ hasText: /steps? of/ });
  await expect(tags).toContainText("Series of checkout.latency");
  await expect(steps).toBeVisible();

  await page.evaluate(() => (window.release(), Promise.allSettled(window.parked)));
  await expect(page.getByRole("heading", { name: "Can't load the chart" })).toBeHidden();
  await expect(page.getByRole("heading", { name: "Can't load the tags" })).toBeHidden();
  await expect(tags).toContainText("Series of checkout.latency");
  await expect(steps).toBeVisible();
});

const QUANTILE_URL = "/metrics?range=1h&name=go_gc_duration_seconds&agg=quantile&quantile=0.9";
const NO_QUANTILE = "summary has no 0.9 quantile";

test("an Aggregation error that arrives after the Aggregation changed is not shown", async ({ page }) => {
  await parkFirstJson(page, "/api/metrics/query");
  await signIn(page, "/metrics");
  await page.goto(QUANTILE_URL);
  await page.waitForFunction(() => window.parked.length === 1);
  const agg = page.getByLabel("Aggregation");
  await agg.selectOption("p95");
  const by = page.getByLabel("Group by");
  await by.focus();

  await page.evaluate(() => (window.release(), Promise.allSettled(window.parked)));
  await expect(page.getByRole("status").filter({ hasText: "The chart did not load." })).toBeVisible();
  await expect(page.getByText(NO_QUANTILE)).toBeHidden();
  await expect(agg).not.toHaveAttribute("aria-invalid");
  await expect(by).toBeFocused();
});

test("a field error from a replaced query is not shown", async ({ page }) => {
  await parkFirstJson(page, "/api/metrics/query");
  let calls = 0;
  await page.route("**/api/metrics/query", (route) =>
    calls++ === 0
      ? route.fulfill({ status: 400, json: { error: "query produces too many groups, add filters or fewer by labels" } })
      : route.continue(),
  );
  await signIn(page, "/metrics");
  await expect(page.getByText(/metrics in this time range/)).toBeVisible();
  await page.getByLabel("Metric", { exact: true }).fill("checkout.latency");
  const by = page.getByLabel("Group by");
  await by.fill("http.route");
  const show = page.getByRole("button", { name: "Show chart" });
  await show.click();
  await page.waitForFunction(() => window.parked.length === 1);
  await show.click();
  const status = page.getByRole("status").filter({ hasText: /steps? of/ });
  await expect(status).toBeVisible();

  await page.evaluate(() => (window.release(), Promise.allSettled(window.parked)));
  await expect(page.getByText("More than 100 groups")).toBeHidden();
  await expect(by).not.toHaveAttribute("aria-invalid");
  await expect(by).not.toBeFocused();
  await expect(status).toBeVisible();
});

test("changing the Metric or Quantile clears the Aggregation error", async ({ page }) => {
  await signIn(page, "/metrics");
  const agg = page.getByLabel("Aggregation");
  const error = page.getByText(NO_QUANTILE);

  await page.goto(QUANTILE_URL);
  await expect(error).toBeVisible();
  await page.getByLabel("Quantile", { exact: true }).fill("0.75");
  await expect(error).toBeHidden();
  await expect(agg).not.toHaveAttribute("aria-invalid");

  await page.goto(QUANTILE_URL);
  await expect(error).toBeVisible();
  await page.getByLabel("Metric", { exact: true }).fill("checkout.latency");
  await expect(error).toBeHidden();
  await expect(agg).not.toHaveAttribute("aria-invalid");
});

test("changing the Step or Group by clears its error", async ({ page }) => {
  await page.route("**/api/metrics/query", (route) =>
    route.fulfill({ status: 400, json: { error: "query produces too many groups, add filters or fewer by labels" } }),
  );
  await signIn(page, "/metrics");
  await page.getByLabel("Metric", { exact: true }).fill("checkout.latency");
  await page.getByLabel("Time range").selectOption("Last 24 hours");
  const step = page.getByLabel("Step");
  await step.selectOption("10 seconds");
  await page.getByRole("button", { name: "Show chart" }).click();
  const tooMany = page.getByText("This step gives more than 1,000 points");
  await expect(tooMany).toBeVisible();
  await expect(step).toHaveAttribute("aria-invalid", "true");
  await step.selectOption("1 hour");
  await expect(tooMany).toBeHidden();
  await expect(step).not.toHaveAttribute("aria-invalid");

  const by = page.getByLabel("Group by");
  await by.fill("http.route");
  await page.getByRole("button", { name: "Show chart" }).click();
  const groups = page.getByText("More than 100 groups");
  await expect(groups).toBeVisible();
  await expect(by).toHaveAttribute("aria-invalid", "true");
  await by.fill("deployment.environment");
  await expect(groups).toBeHidden();
  await expect(by).not.toHaveAttribute("aria-invalid");
  await expect(by).toHaveAccessibleDescription(
    "Attribute keys separated by commas, for example http.route, service.name. The chart draws one line per combination of values.",
  );
});

test("a Group by error that arrives after the Attributes changed is not shown", async ({ page }) => {
  await parkFirstJson(page, "/api/metrics/query");
  await page.route("**/api/metrics/query", (route) =>
    route.fulfill({ status: 400, json: { error: "query produces too many groups, add filters or fewer by labels" } }),
  );
  await signIn(page, "/metrics");
  await expect(page.getByText(/metrics in this time range/)).toBeVisible();
  await page.getByLabel("Metric", { exact: true }).fill("checkout.latency");
  const by = page.getByLabel("Group by");
  await by.fill("http.route");
  await page.getByRole("button", { name: "Show chart" }).click();
  await page.waitForFunction(() => window.parked.length === 1);
  await page.getByText("More filters").click();
  const attributes = page.getByLabel("Attributes");
  await attributes.fill("deployment.environment=production");

  await page.evaluate(() => (window.release(), Promise.allSettled(window.parked)));
  await expect(page.getByRole("status").filter({ hasText: "The chart did not load." })).toBeVisible();
  await expect(page.getByText("More than 100 groups")).toBeHidden();
  await expect(by).not.toHaveAttribute("aria-invalid");
  await expect(attributes).toBeFocused();
});
