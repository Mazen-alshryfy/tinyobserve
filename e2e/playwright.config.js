import { defineConfig, devices } from "@playwright/test";

export default defineConfig({
  testDir: "tests",
  forbidOnly: !!process.env.CI,
  retries: 0,
  workers: 1,
  use: {
    baseURL: "http://127.0.0.1:18080",
    trace: "retain-on-failure",
    screenshot: "only-on-failure",
  },
  webServer: {
    command: "rm -rf .data && ../target/debug/tinyobserve --config config.toml",
    url: "http://127.0.0.1:18080/",
    reuseExistingServer: false,
  },
  projects: [
    { name: "seed", testMatch: "seed.setup.js" },
    {
      name: "chromium",
      use: { ...devices["Desktop Chrome"] },
      dependencies: ["seed"],
      testIgnore: "seed.setup.js",
    },
  ],
});
