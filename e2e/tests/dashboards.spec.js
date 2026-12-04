import { expect, test } from "@playwright/test";
import { signIn } from "./sign-in.js";

test("open a Dashboard and switch its Variable", async ({ page }) => {
  await signIn(page, "/dashboards");
  await page.getByRole("link", { name: /Checkout/ }).click();
  await expect(page.getByRole("heading", { level: 1, name: "Checkout" })).toBeVisible();

  const series = page.getByRole("region", { name: "Checkout latency", exact: true });
  const value = page.getByRole("region", { name: "Checkout latency, whole range" });
  const errors = page.getByRole("region", { name: "Checkout errors" });
  const lines = errors.getByRole("list", { name: "Log lines, newest first" });

  await expect(
    series.getByRole("img", { name: /Chart of checkout\.latency, Average, by http\.route/ }),
  ).toBeVisible();
  await expect(series.getByRole("checkbox", { name: /http\.route=\/pay/ })).toBeVisible();
  await expect(value.getByRole("listitem")).toContainText("OK");
  await expect(value.getByRole("listitem")).toContainText("0.2");
  await expect(lines).toContainText("payment declined (production)");
  await expect(lines).not.toContainText("(staging)");

  await page.getByLabel("deployment.environment").selectOption({ label: "staging" });
  await expect(page).toHaveURL(/var=staging/);

  await expect(series.getByRole("checkbox", { name: /http\.route=\/cart/ })).toBeVisible();
  await expect(series.getByRole("checkbox", { name: /\/pay/ })).toHaveCount(0);
  await expect(value.getByRole("listitem")).toContainText("Warning");
  await expect(value.getByRole("listitem")).toContainText("0.8");
  await expect(page.getByRole("status")).toContainText("1 warning");
  await expect(lines).toContainText("payment declined (staging)");
  await expect(lines).not.toContainText("(production)");
});

test("a value Panel shows any quantile", async ({ page }) => {
  await signIn(page, "/dashboards");
  await page.getByRole("link", { name: /Go runtime/ }).click();
  const panel = page.getByRole("region", { name: "go_gc_duration_seconds, quantile 0.75" });
  await expect(panel.getByRole("listitem")).toContainText("0.003");
});

test("Open in Logs keeps every attribute filter", async ({ page }) => {
  await signIn(page, "/dashboards");
  await page.getByRole("link", { name: /Checkout/ }).click();
  await page.getByLabel("deployment.environment").selectOption({ label: "staging" });

  const errors = page.getByRole("region", { name: "Checkout errors" });
  const lines = errors.getByRole("list", { name: "Log lines, newest first" });
  await expect(lines).toContainText("payment declined (staging)");
  await expect(lines).not.toContainText("card expired");

  await errors.getByRole("link", { name: "Open in Logs" }).click();
  await expect(page.getByRole("status")).toContainText("Showing 3 logs");
  const logs = page.getByRole("list", { name: "Logs, newest first" });
  await expect(logs).toContainText("payment declined (staging)");
  await expect(logs).not.toContainText("card expired");
  await expect(logs).not.toContainText("(production)");
  await expect(page.getByLabel("Attributes", { exact: true })).toHaveValue(
    '"flag=checkout.v2"=" on "\ndeployment.environment=staging',
  );

  await page.reload();
  await expect(page.getByRole("status")).toContainText("Showing 3 logs");
});

test("a value Panel puts the worst tiles first", async ({ page }) => {
  await signIn(page, "/dashboards");
  await page.getByRole("link", { name: /Queues/ }).click();
  const labels = (title) =>
    page.getByRole("region", { name: title, exact: true }).getByRole("listitem").getByText(/^queue=q\d$/);

  // The API order follows the hashed Series id.
  await expect(labels("Queue depth")).toHaveText([
    "queue=q8", "queue=q9", "queue=q2", "queue=q3", "queue=q1", "queue=q6", "queue=q7", "queue=q4", "queue=q5",
  ]);
  await expect(labels("Queue depth by level")).toHaveText([
    "queue=q8", "queue=q9", "queue=q7", "queue=q6", "queue=q4", "queue=q5", "queue=q2", "queue=q3", "queue=q1",
  ]);
});

test("value tiles show their status bar in forced colours", async ({ page }) => {
  const canvasText = () =>
    page.evaluate(() => {
      const probe = Object.assign(document.createElement("i"), { style: "color: CanvasText" });
      document.body.append(probe);
      const colour = getComputedStyle(probe).color;
      probe.remove();
      return colour;
    });
  const valueOffset = (tile) =>
    tile.evaluate((t) => t.querySelector(".tile-value").getBoundingClientRect().left - t.getBoundingClientRect().left);

  const panel = (title) => page.getByRole("region", { name: title, exact: true });

  await signIn(page, "/dashboards");
  await expect(page.getByRole("link", { name: /Queues/ })).toBeVisible();
  for (const colorScheme of ["light", "dark"]) {
    for (const width of [320, 1280]) {
      await page.setViewportSize({ width, height: 900 });
      await page.emulateMedia({ forcedColors: "active", colorScheme });
      await page.goto("/dashboards");
      await page.getByRole("link", { name: /Queues/ }).click();
      const level = panel("Queue depth by level");
      const neutral = panel("Queue depth");
      await expect(level.getByRole("listitem")).toHaveCount(9);
      await expect(neutral.getByRole("listitem")).toHaveCount(9);

      for (const text of ["OK", "Warning", "Critical"]) {
        await expect(level.locator(".tile-level").getByText(text, { exact: true })).toHaveCount(3);
      }
      for (const label of await level.locator(".tile-level").all()) await expect(label).toBeVisible();
      const reference = await canvasText();
      const levelTiles = await level.getByRole("listitem").all();
      const neutralTiles = await neutral.getByRole("listitem").all();
      for (const tile of levelTiles) {
        await expect(tile).toHaveCSS("border-left-style", "solid");
        await expect(tile).toHaveCSS("border-left-width", "4px");
        await expect(tile).toHaveCSS("border-left-color", reference);
        await expect(tile.locator(".tile-level")).toHaveCSS("color", reference);
      }
      for (const tile of neutralTiles) await expect(tile).toHaveCSS("border-left-style", "none");

      const offsets = [await valueOffset(neutralTiles[0]), await valueOffset(levelTiles[0])];
      expect(Math.abs(offsets[0] - offsets[1])).toBeLessThanOrEqual(1);

      await page.emulateMedia({ forcedColors: "none", colorScheme });
      for (const tile of [...levelTiles, ...neutralTiles]) await expect(tile).toHaveCSS("border-left-style", "none");
      for (const tile of levelTiles) await expect(tile).toHaveCSS("background-image", /linear-gradient/);
      for (const tile of neutralTiles) await expect(tile).toHaveCSS("background-image", "none");
    }
  }
});

async function gated(page) {
  const gate = { mode: "ok", held: null, release: null };
  gate.arm = () => (gate.held = new Promise((done) => (gate.release = done)));
  gate.arm();
  await page.route("**/api/metrics/query", async (route) => {
    await gate.held;
    if (gate.mode === "fail") return route.fulfill({ status: 500, body: "boom" });
    if (gate.mode === "empty") return route.fulfill({ json: { timestamps_unix_nano: [], groups: [] } });
    return route.continue();
  });
  return gate;
}

test("cards and the cards below them stay put while charts load", async ({ page }) => {
  const gate = await gated(page);
  await signIn(page, "/dashboards");
  await page.getByRole("link", { name: /Checkout/ }).click();
  const series = page.getByRole("region", { name: "Checkout latency", exact: true });
  const value = page.getByRole("region", { name: "Checkout latency, whole range" });
  const errors = page.getByRole("region", { name: "Checkout errors" });

  await expect(series.getByText("Loading chart…")).toBeVisible();
  const before = [
    (await series.boundingBox()).height,
    (await value.boundingBox()).height,
    (await errors.boundingBox()).y,
  ];
  gate.release();
  await expect(series.getByRole("img")).toBeVisible();
  await expect(value.getByRole("listitem")).toBeVisible();
  expect((await series.boundingBox()).height).toBeCloseTo(before[0], 0);
  expect((await value.boundingBox()).height).toBeCloseTo(before[1], 0);
  expect((await errors.boundingBox()).y).toBeCloseTo(before[2], 0);

  gate.arm();
  await page.getByLabel("deployment.environment").selectOption({ label: "staging" });
  await expect(series).toHaveAttribute("aria-busy", "true");
  await expect(series.getByText("Loading chart…")).toBeHidden();
  expect((await series.boundingBox()).height).toBeCloseTo(before[0], 0);
  expect((await errors.boundingBox()).y).toBeCloseTo(before[2], 0);
  gate.release();
  await expect(series.getByRole("checkbox", { name: /http\.route=\/cart/ })).toBeVisible();
  expect((await series.boundingBox()).height).toBeCloseTo(before[0], 0);
  expect((await errors.boundingBox()).y).toBeCloseTo(before[2], 0);
});

test("a failed or empty Panel keeps its height through Try again", async ({ page }) => {
  const gate = await gated(page);
  gate.mode = "fail";
  await signIn(page, "/dashboards");
  await page.getByRole("link", { name: /Checkout/ }).click();
  const series = page.getByRole("region", { name: "Checkout latency", exact: true });
  const failed = series.getByRole("heading", { name: "Can't load this chart" });

  await expect(series.getByText("Loading chart…")).toBeVisible();
  const { height } = await series.boundingBox();
  gate.release();
  await expect(failed).toBeVisible();
  expect((await series.boundingBox()).height).toBeCloseTo(height, 0);

  gate.arm();
  gate.mode = "ok";
  await series.getByRole("button", { name: "Try again" }).click();
  await expect(series).toHaveAttribute("aria-busy", "true");
  await expect(failed).toBeVisible();
  await expect(series.getByText("Loading chart…")).toBeHidden();
  expect((await series.boundingBox()).height).toBeCloseTo(height, 0);
  gate.release();
  await expect(series.getByRole("img")).toBeVisible();
  expect((await series.boundingBox()).height).toBeCloseTo(height, 0);

  gate.arm();
  gate.mode = "empty";
  await page.getByLabel("deployment.environment").selectOption({ label: "staging" });
  gate.release();
  await expect(series.getByRole("heading", { name: "No data" })).toBeVisible();
  expect((await series.boundingBox()).height).toBeCloseTo(height, 0);
});

test("logs Panel times follow a resize", async ({ page }) => {
  await signIn(page, "/dashboards");
  await page.getByRole("link", { name: /Checkout/ }).click();
  const lines = page.getByRole("region", { name: "Checkout errors" }).getByRole("list", { name: "Log lines, newest first" });
  await expect(lines).toContainText("payment declined (production)");
  const times = lines.locator("time");
  const time = times.first();
  await expect(time).toHaveText(/^\d{4}-/);

  await page.setViewportSize({ width: 320, height: 720 });
  await expect(time).toHaveText(/^(\d{2}-\d{2} )?\d{2}:\d{2}:\d{2}\.\d{3}$/);
  await expect(times.filter({ hasText: /^\d{4}-/ })).toHaveCount(0);
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth)).toBe(true);

  await page.setViewportSize({ width: 1280, height: 720 });
  await expect(time).toHaveText(/^\d{4}-/);
  await expect(times.filter({ hasNotText: /^\d{4}-/ })).toHaveCount(0);
});

test("logs Panel rows stay readable at 320 px with 200% text", async ({ page }) => {
  const now = Date.now();
  const body = "x".repeat(10000);
  const service = "s".repeat(60);
  await page.route("**/api/logs/search", async (route) => {
    const response = await route.fetch();
    const json = await response.json();
    const make = (nanos, svc, text) => {
      const log = structuredClone(json.logs[0]);
      log.time_unix_nano = String(nanos);
      log.resource_attributes["service.name"] = svc;
      log.body = text;
      return log;
    };
    json.logs = [make(BigInt(now) * 1000000n, service, body), make((BigInt(now) - 2n * 86400000n) * 1000000n, "checkout", "older line")];
    await route.fulfill({ response, json });
  });
  await page.clock.setFixedTime(now);
  await page.setViewportSize({ width: 320, height: 640 });
  await signIn(page, "/dashboards");
  await page.getByRole("link", { name: /Checkout/ }).click();
  const lines = page.getByRole("region", { name: "Checkout errors" }).getByRole("list", { name: "Log lines, newest first" });
  await expect(lines.getByRole("listitem")).toHaveCount(2);
  await expect(lines).toContainText(service);

  const measure = () =>
    lines.evaluate((ol) => ({
      page: document.documentElement.scrollWidth <= innerWidth,
      rows: [...ol.querySelectorAll("summary")].map((summary) => {
        const time = summary.querySelector("time");
        const msg = summary.querySelector(".msg");
        return {
          time: [time.getBoundingClientRect().width, time.scrollWidth - time.clientWidth],
          font: parseFloat(getComputedStyle(summary).fontSize),
          svc: summary.querySelector(".svc").getBoundingClientRect().width,
          height: summary.getBoundingClientRect().height,
          lines: msg.getBoundingClientRect().height / parseFloat(getComputedStyle(msg).lineHeight),
        };
      }),
    }));
  let font;
  for (const [size, today] of [["100%", 140], ["200%", 360]]) {
    if (size === "200%") await page.evaluate(() => (document.documentElement.style.fontSize = "200%"));
    const { page: fits, rows } = await measure();
    expect(fits).toBe(true);
    if (font) expect(rows[0].font).toBeCloseTo(2 * font, 0);
    font = rows[0].font;
    for (const row of rows) {
      expect(row.time[0]).toBeGreaterThan(0);
      expect(row.time[1]).toBeLessThanOrEqual(0);
      expect(row.svc).toBeGreaterThan(0);
    }
    expect(rows[0].height).toBeLessThan(today);
    expect(rows[1].height).toBeLessThan(size === "200%" ? 400 : 140);
    expect(rows[0].lines).toBeGreaterThan(2.5);
    expect(rows[0].lines).toBeLessThan(3.2);
  }

  await lines.getByRole("listitem").first().locator("summary").click();
  const pre = lines.locator(".detail > pre:visible");
  await expect(pre).toHaveText(body);
  expect(await pre.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
  expect((await measure()).page).toBe(true);
});

test("the status line keeps the cards still at 320 px", async ({ page }) => {
  const gate = await gated(page);
  await page.setViewportSize({ width: 320, height: 720 });
  await signIn(page, "/dashboards");
  await page.getByRole("link", { name: /Checkout/ }).click();
  const series = page.getByRole("region", { name: "Checkout latency", exact: true });
  await page.getByLabel("deployment.environment").selectOption({ label: "staging" });
  await expect(series.getByText("Loading chart…")).toBeVisible();
  const before = (await series.boundingBox()).y;
  gate.release();
  await expect(page.getByRole("status")).toContainText("1 warning");
  expect((await series.boundingBox()).y).toBeCloseTo(before, 0);
});

test("a Dashboard with no Panels shows no range form", async ({ page }) => {
  await signIn(page, "/dashboards");
  await page.getByRole("link", { name: /Empty/ }).click();
  await expect(page.getByRole("heading", { level: 1, name: "Empty" })).toBeVisible();
  await expect(page.getByRole("heading", { name: "No panels" })).toBeVisible();
  await expect(page.getByText("This dashboard has no panels yet. Add one in the config file.")).toBeVisible();
  await expect(page.getByLabel("Time range")).toBeHidden();
  await expect(page.getByRole("button", { name: "Update charts" })).toBeHidden();

  await page.getByRole("link", { name: "All dashboards" }).click();
  await page.getByRole("link", { name: /Checkout/ }).click();
  await expect(page.getByRole("button", { name: "Update charts" })).toBeVisible();
});

test("value cards on one line have the same height", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 720 });
  await signIn(page, "/dashboards");
  await page.getByRole("link", { name: /Go runtime/ }).click();
  const a = page.getByRole("region", { name: "go_gc_duration_seconds, quantile 0.75" });
  const b = page.getByRole("region", { name: "GC pause, p75" });
  await expect(a.getByRole("listitem")).toContainText("0.003");
  await expect(b.getByRole("listitem")).toContainText("OK");

  const [ra, rb] = await page.evaluate(
    ([x, y]) => [x, y].map((el) => el.getBoundingClientRect().toJSON()),
    [await a.elementHandle(), await b.elementHandle()],
  );
  expect(rb.x).toBeGreaterThanOrEqual(ra.x + ra.width);
  expect(Math.abs(ra.y - rb.y)).toBeLessThanOrEqual(1);
  expect(Math.abs(ra.height - rb.height)).toBeLessThanOrEqual(1);
});

test("an Orders Dashboard keeps large integers and Doubles exact", async ({ page }) => {
  await signIn(page, "/dashboards");
  await page.getByRole("link", { name: /Orders/ }).click();
  const expired = page.getByRole("region", { name: "Expired cards", exact: true });
  const byId = page.getByRole("region", { name: "Orders by id", exact: true });
  const lines = (panel) => panel.getByRole("list", { name: "Log lines, newest first" });

  for (const panel of [expired, byId]) {
    await expect(lines(panel)).toContainText("card expired (production)");
    await expect(lines(panel)).not.toContainText("(staging)");
  }

  const intRatio = page.getByRole("region", { name: "Int ratio", exact: true });
  await expect(intRatio.getByRole("heading", { name: "No logs found" })).toBeVisible();
  await expect(intRatio).not.toContainText("card expired");

  await page.getByLabel("order.id").selectOption({ label: "9007199254740992" });
  await expect(page).toHaveURL(/var=9007199254740992/);
  for (const panel of [expired, byId]) {
    await expect(lines(panel)).toContainText("card expired (staging)");
    await expect(lines(panel)).not.toContainText("(production)");
  }

  await page.reload();
  await expect(page.getByLabel("order.id")).toHaveValue("1");
  for (const panel of [expired, byId]) {
    await expect(lines(panel)).toContainText("card expired (staging)");
    await expect(lines(panel)).not.toContainText("(production)");
  }

  await expired.getByRole("link", { name: "Open in Logs" }).click();
  await expect(page.getByLabel("Attributes", { exact: true })).toHaveValue("ratio=1.0\norder.id=9007199254740992");
  const logs = page.getByRole("list", { name: "Logs, newest first" });
  await expect(logs).toContainText("card expired (staging)");
  await expect(logs).not.toContainText("(production)");
});

test("without JSON source text a Dashboard Variable keeps today's rounding", async ({ page }) => {
  await page.addInitScript(() => {
    const parse = JSON.parse;
    JSON.parse = function (text, reviver) {
      return parse.call(this, text, reviver && function (k, v) { return reviver.call(this, k, v); });
    };
  });
  await signIn(page, "/dashboards");
  await page.getByRole("link", { name: /Orders/ }).click();
  const byId = page.getByRole("region", { name: "Orders by id", exact: true });
  const lines = byId.getByRole("list", { name: "Log lines, newest first" });
  await expect(lines).toContainText("card expired (staging)");
  await expect(lines).not.toContainText("(production)");
});

test("a Dashboards load cut short by signing out shows no error after signing in again", async ({ page }) => {
  await page.addInitScript(() => {
    const json = Response.prototype.json;
    let parked = false;
    Response.prototype.json = function () {
      if (parked || !this.url.endsWith("/api/dashboards")) return json.call(this);
      parked = true;
      window.staleRead = new Promise((go) => (window.releaseBody = go)).then(() => json.call(this));
      return window.staleRead;
    };
  });
  let calls = 0;
  await page.route("**/api/dashboards", (route) =>
    calls++ === 1 ? route.fulfill({ status: 500, json: { error: "boom" } }) : route.continue(),
  );
  await signIn(page, "/dashboards");
  await expect(page.getByRole("status").filter({ hasText: "Loading dashboards…" })).toBeVisible();
  await page.waitForFunction(() => !!window.staleRead);

  await page.getByRole("button", { name: "Sign out" }).filter({ visible: true }).click();
  await expect(page.getByRole("heading", { name: "Sign in" })).toBeVisible();
  await page.getByLabel("API token").fill("e2e-api-token");
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("link", { name: /Checkout/ })).toBeVisible();

  await page.evaluate(() => {
    window.releaseBody();
    return window.staleRead.then(() => {}, () => {});
  });
  await expect(page.getByRole("heading", { name: "Can't load the dashboards" })).toBeHidden();
  await expect(page.getByRole("link", { name: /Checkout/ })).toBeVisible();
});
