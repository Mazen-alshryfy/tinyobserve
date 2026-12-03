import { expect, test } from "@playwright/test";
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
