import { expect } from "@playwright/test";

export async function signIn(page, path) {
  await page.goto(path);
  await expect(page.getByRole("heading", { name: "Sign in" })).toBeVisible();
  await page.getByLabel("API token").fill("e2e-api-token");
  await page.getByRole("button", { name: "Sign in" }).click();
}
