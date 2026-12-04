import { expect, test } from "@playwright/test";
import { parkFirstJson } from "./park.js";
import { signIn } from "./sign-in.js";

test("search, expand and page logs", async ({ page }) => {
  await signIn(page, "/");
  await page.getByLabel("Message contains").fill("order");
  await page.getByRole("button", { name: "Search", exact: true }).click();

  const logs = page.getByRole("list", { name: "Logs, newest first" });
  await expect(page.getByRole("status")).toContainText("Showing 100 logs, newest first");
  await expect(logs.getByRole("listitem")).toHaveCount(100);

  const newest = logs.getByRole("listitem").filter({ hasText: "order 150 placed" });
  await newest.click();
  await expect(page.getByRole("heading", { name: "Resource attributes" })).toBeVisible();
  await expect(newest).toContainText("deployment.environment");

  await page.getByRole("button", { name: "Load older logs" }).click();
  await expect(page.getByRole("status")).toContainText("Showing 150 logs");
  await expect(logs.getByRole("listitem")).toHaveCount(150);
  await expect(page.getByText("No older logs in this range.")).toBeVisible();
  await expect(logs.getByRole("listitem").filter({ hasText: "order 1 placed" })).toBeVisible();
});

test("a saved attr URL keeps its meaning", async ({ page }) => {
  await signIn(page, "/?range=1h&attr=%22tier%22%3Dgold&attr=deployment.environment%3Dstaging");
  await expect(page.getByRole("status")).toContainText("Showing 1 log");
  await expect(page.getByRole("list", { name: "Logs, newest first" })).toContainText("card expired (staging)");
  await expect(page.getByLabel("Attributes", { exact: true })).toHaveValue(
    '"\\"tier\\""=gold\ndeployment.environment=staging',
  );

  await page.reload();
  await expect(page.getByRole("status")).toContainText("Showing 1 log");
  await expect(page).toHaveURL(/qattr=/);
  await expect(page.locator("#attributes-hint")).toContainText('Quote a key that contains =, for example "flag=checkout.v2"=on.');
});

test("an integer attribute above 2^53 matches exactly", async ({ page }) => {
  await signIn(page, "/?range=1h&attr=order.id%3D9007199254740993");
  const logs = page.getByRole("list", { name: "Logs, newest first" });
  await expect(logs).toContainText("card expired (production)");
  await expect(logs).not.toContainText("(staging)");
});

test("logs page rows stay readable at 320 px with 200% text", async ({ page }) => {
  const now = Date.now();
  const body = "x".repeat(10000);
  const service = "s".repeat(60);
  await page.route("**/api/logs/search", async (route) => {
    const response = await route.fetch();
    if (!response.ok()) return route.fulfill({ response });
    const json = await response.json();
    const make = (nanos, svc, text) => {
      const log = structuredClone(json.logs[0]);
      log.time_unix_nano = String(nanos);
      log.resource_attributes["service.name"] = svc;
      log.body = text;
      return log;
    };
    json.logs = [make(BigInt(now) * 1000000n, service, body), make((BigInt(now) - 2n * 86400000n) * 1000000n, "checkout", "older line")];
    json.next_cursor = null;
    await route.fulfill({ response, json });
  });
  await page.clock.setFixedTime(now);
  await page.setViewportSize({ width: 320, height: 640 });
  await signIn(page, "/");
  const lines = page.getByRole("list", { name: "Logs, newest first" });
  await expect(lines.getByRole("listitem")).toHaveCount(2);
  await expect(lines.locator("summary").first()).toContainText(service);
  const times = lines.locator("time");
  await expect(times.first()).toHaveText(/^\d{2}:\d{2}:\d{2}\.\d{3}$/);
  await expect(times.nth(1)).toHaveText(/^\d{2}-\d{2} \d{2}:\d{2}:\d{2}\.\d{3}$/);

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
  for (const [size, today, earlier] of [["100%", 140, 140], ["200%", 360, 400]]) {
    if (size === "200%") await page.evaluate(() => (document.documentElement.style.fontSize = "200%"));
    const { page: fits, rows } = await measure();
    expect(fits).toBe(true);
    if (font) expect(rows[0].font).toBeCloseTo(2 * font, 0);
    font = rows[0].font;
    for (const row of rows) {
      expect(row.time[0]).toBeGreaterThan(0);
      expect(row.time[1]).toBeLessThanOrEqual(0);
      expect(row.svc).toBeGreaterThan(2 * row.font);
    }
    expect(rows[0].height).toBeLessThan(today);
    expect(rows[1].height).toBeLessThan(earlier);
    expect(rows[0].lines).toBeGreaterThan(2.5);
    expect(rows[0].lines).toBeLessThan(3.2);
  }

  await lines.getByRole("listitem").first().locator("summary").click();
  const pre = lines.locator(".detail > pre:visible");
  await expect(pre).toHaveText(body);
  expect(await pre.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
  expect((await measure()).page).toBe(true);

  await page.evaluate(() => (document.documentElement.style.fontSize = ""));
  await page.setViewportSize({ width: 1280, height: 800 });
  const sameLine = await lines.evaluate((ol) =>
    [...ol.querySelectorAll("summary")].map((summary) => {
      const time = summary.querySelector("time").getBoundingClientRect();
      return [".svc", ".msg"].every((sel) => {
        const r = summary.querySelector(sel).getBoundingClientRect();
        return r.top < time.bottom && r.bottom > time.top;
      });
    }),
  );
  expect(sameLine).toEqual([true, true]);
});

test("a Logs search replaced by a newer one shows no stale error", async ({ page }) => {
  await parkFirstJson(page, "/api/logs/search");
  let calls = 0;
  await page.route("**/api/logs/search", (route) =>
    calls++ === 1 ? route.fulfill({ status: 500, json: { error: "boom" } }) : route.continue(),
  );
  await signIn(page, "/");
  await page.waitForFunction(() => window.parked.length === 1);
  await page.getByRole("button", { name: "Search", exact: true }).filter({ visible: true }).click();

  const status = page.getByRole("status").filter({ hasText: "Showing 100 logs" });
  await expect(status).toBeVisible();

  await page.evaluate(() => (window.release(), Promise.allSettled(window.parked)));
  await expect(page.getByRole("heading", { name: "The search did not work" }).filter({ visible: true })).toHaveCount(0);
  await expect(status).toBeVisible();
});
