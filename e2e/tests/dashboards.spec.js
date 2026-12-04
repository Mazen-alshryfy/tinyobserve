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
