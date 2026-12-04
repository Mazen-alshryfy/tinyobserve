import { defineConfig, devices } from "@playwright/test";

export default defineConfig({
  testDir: "tests",
  forbidOnly: !!process.env.CI,
  retries: 0,
  workers: 1,
  use: {
    baseURL: "http://tinyobserve:18080",
    trace: "retain-on-failure",
    screenshot: "only-on-failure",
  },
  projects: [
    { name: "seed", testMatch: "seed.setup.js" },
    { name: "collector", testMatch: "collector.spec.js" },
    { name: "mcp", testMatch: "mcp.spec.js", dependencies: ["seed"] },
    {
      name: "chromium",
      use: { ...devices["Desktop Chrome"] },
      dependencies: ["seed"],
      testIgnore: ["seed.setup.js", "collector.spec.js", "mcp.spec.js"],
    },
    {
      name: "firefox",
      use: { ...devices["Desktop Firefox"] },
      dependencies: ["seed"],
      testIgnore: ["seed.setup.js", "collector.spec.js", "mcp.spec.js"],
    },
  ],
});
