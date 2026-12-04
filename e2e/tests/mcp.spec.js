import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { expect, test } from "@playwright/test";
import Ajv2020 from "ajv/dist/2020.js";
import { SEEDED_TRACE_ID } from "./seed.js";

const run = promisify(execFile);
const ajv = new Ajv2020({ allowUnionTypes: true });

// Each call spawns the official MCP Inspector CLI against the HTTP endpoint.
// A tool failure (isError) or a protocol break makes the CLI exit non-zero.
async function inspector(...args) {
  const { stdout } = await run(
    "./node_modules/.bin/inspector",
    [
      "--cli",
      "http://tinyobserve:18080/mcp",
      "--transport",
      "http",
      "--header",
      "Authorization: Bearer e2e-api-token",
      ...args,
    ],
    { timeout: 30_000 },
  );
  return JSON.parse(stdout);
}

async function call(tool, args = {}) {
  const pairs = Object.entries(args).map(
    ([key, value]) => `${key}=${typeof value === "string" ? value : JSON.stringify(value)}`,
  );
  const result = await inspector(
    "--method",
    "tools/call",
    "--tool-name",
    tool,
    ...(pairs.length ? ["--tool-arg", ...pairs] : []),
  );
  expect(result.isError, `${tool} isError`).toBe(false);
  expect(Array.isArray(result.content), `${tool} content`).toBe(true);
  return JSON.parse(result.content[0].text);
}

function lastHour() {
  const now = BigInt(Date.now()) * 1_000_000n;
  return {
    start_unix_nano: String(now - 3_600_000_000_000n),
    end_unix_nano: String(now + 60_000_000_000n),
  };
}

const TOOLS = [
  "get_metric_tags",
  "get_trace",
  "list_dashboards",
  "list_metric_names",
  "list_monitors",
  "query_metrics",
  "search_logs",
  "search_traces",
];

let tools;

test.beforeAll(async () => {
  ({ tools } = await inspector("--method", "tools/list"));
});

function checkSchema(name) {
  const tool = tools.find((t) => t.name === name);
  expect(tool, `${name} listed`).toBeTruthy();
  expect(() => ajv.compile(tool.inputSchema), `${name} inputSchema`).not.toThrow();
}

test("tools/list", () => {
  expect(tools.map((tool) => tool.name).sort(), "tools/list names").toEqual(TOOLS);
});

test("search_logs", async () => {
  checkSchema("search_logs");
  const { logs } = await call("search_logs", {
    ...lastHour(),
    service: "checkout",
    text: "card expired",
    min_severity: "error",
    limit: 5,
  });
  expect(logs.map((log) => log.body).sort()).toEqual([
    "card expired (production)",
    "card expired (staging)",
  ]);
});

test("search_traces", async () => {
  checkSchema("search_traces");
  const { traces } = await call("search_traces", {
    ...lastHour(),
    service: "checkout",
    operation: "seeded span",
    limit: 5,
  });
  expect(traces.map((trace) => trace.trace_id)).toEqual([SEEDED_TRACE_ID]);
});

test("get_trace", async () => {
  checkSchema("get_trace");
  const trace = await call("get_trace", { trace_id: SEEDED_TRACE_ID });
  expect(trace.trace_id).toBe(SEEDED_TRACE_ID);
  expect(trace.spans.map((span) => span.name)).toEqual(["seeded span"]);
});

test("list_metric_names", async () => {
  checkSchema("list_metric_names");
  const { metrics } = await call("list_metric_names", lastHour());
  expect(metrics.map((metric) => metric.name)).toContain("checkout.latency");
});

test("get_metric_tags", async () => {
  checkSchema("get_metric_tags");
  const { tags } = await call("get_metric_tags", { name: "checkout.latency", ...lastHour() });
  const route = tags.find((tag) => tag.key === "http.route");
  expect(route.values.map((v) => v.value).sort()).toEqual(["/cart", "/pay"]);
});

test("query_metrics", async () => {
  checkSchema("query_metrics");
  const { groups } = await call("query_metrics", {
    name: "checkout.latency",
    ...lastHour(),
    step_nanos: "3660000000000",
    aggregation: "last",
    attributes: { "http.route": "/pay" },
    by: ["http.route"],
  });
  expect(groups.map((group) => group.labels)).toEqual([{ "http.route": "/pay" }]);
  const values = groups.flatMap((group) => group.values).filter((v) => v !== null);
  expect(values.length).toBeGreaterThan(0);
  expect([...new Set(values)]).toEqual([0.2]);
});

test("list_monitors", async () => {
  checkSchema("list_monitors");
  const { monitors } = await call("list_monitors");
  expect(monitors.map((monitor) => monitor.name)).toEqual(["e2e-quiet"]);
});

test("list_dashboards", async () => {
  checkSchema("list_dashboards");
  const { dashboards } = await call("list_dashboards");
  expect(dashboards.map((dashboard) => dashboard.title)).toContain("Checkout");
});
