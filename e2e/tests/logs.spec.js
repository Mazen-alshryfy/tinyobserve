import { expect, test } from "@playwright/test";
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
