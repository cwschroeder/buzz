import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

// Guards GHSA-rx28-c24h-x234, GHSA-w7p6-25gg-jppr, GHSA-25qv-j4h4-x525 and
// GHSA-8862-65x6-997w: ws 8.23.x before 8.23.4 has known vulnerabilities;
// jsdom must stay on the fixed 8.23.4 resolution in the lockfile.
const root = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const lock = readFileSync(resolve(root, "pnpm-lock.yaml"), "utf8");
const workspace = readFileSync(resolve(root, "pnpm-workspace.yaml"), "utf8");

test("lockfile resolves ws to the fixed 8.23.4 release", () => {
  assert.ok(
    /^ {2}ws@8\.23\.4:$/m.test(lock),
    "ws 8.23.4 package entry missing",
  );
  assert.ok(
    /^ {6}ws: 8\.23\.4$/m.test(lock),
    "jsdom snapshot does not resolve ws 8.23.4",
  );
  assert.ok(
    /^ {2}ws@8\.21\.1: 8\.23\.4$/m.test(lock),
    "override resolution does not select ws 8.23.4",
  );
  assert.ok(
    !/^ {2}ws@8\.23\.[0-3]:$/m.test(lock),
    "vulnerable ws 8.23.x still present",
  );
  assert.match(
    workspace,
    /^\s+"ws@8\.21\.1": 8\.23\.4\b/m,
    "workspace override does not pin ws 8.23.4",
  );
});
