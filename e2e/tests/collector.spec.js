import { expect, test } from "@playwright/test";

// Each Signal gets 90s to be read back: the Collector's first export can
// land after a few retries while tinyobserve starts.
test.describe.configure({ timeout: 120_000 });

function lastHour() {
  const now = BigInt(Date.now()) * 1_000_000n;
  return {
    start_unix_nano: String(now - 3_600_000_000_000n),
    end_unix_nano: String(now + 60_000_000_000n),
  };
}

async function read(request, path, query) {
  const res = await request.post(path, {
    headers: { authorization: "Bearer e2e-api-token" },
    data: { ...lastHour(), ...query },
    timeout: 5_000,
  });
  expect(res.status(), path).toBe(200);
  return res.json();
}

test("logs from the Collector are read back", async ({ request }) => {
  await expect(async () => {
    const { logs } = await read(request, "/api/logs/search", {
      service: "collector",
    });
    expect(logs.map((log) => log.body)).toContain("collector log");
  }).toPass({ timeout: 90_000 });
});

test("metrics from the Collector are read back", async ({ request }) => {
  await expect(async () => {
    const { groups } = await read(request, "/api/metrics/query", {
      name: "collector.gauge",
      step_nanos: "3660000000000",
      aggregation: "last",
      attributes: { "service.name": "collector" },
    });
    expect(groups.flatMap((group) => group.values)).toContain(42);
  }).toPass({ timeout: 90_000 });
});

test("traces from the Collector are read back", async ({ request }) => {
  await expect(async () => {
    const { traces } = await read(request, "/api/traces/search", {
      service: "collector",
    });
    expect(traces.map((trace) => trace.root?.name)).toContain("collector span");
  }).toPass({ timeout: 90_000 });
});
