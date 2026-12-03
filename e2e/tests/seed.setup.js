import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { test } from "@playwright/test";

const seed = fileURLToPath(new URL("../../target/debug/examples/seed", import.meta.url));

test("seed the server", () => {
  execFileSync(seed, ["127.0.0.1:14318", "e2e-ingest-token"]);
});
