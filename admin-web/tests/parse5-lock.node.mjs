import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

// Guards GHSA-wp8c-jm64-5g84: parse5 8.0.1 throws RangeError on consecutive low
// surrogates; jsdom must stay on the fixed 8.1.1 resolution in the lockfile.
const root = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const lock = readFileSync(resolve(root, "pnpm-lock.yaml"), "utf8");

test("lockfile resolves parse5 to the fixed 8.1.1 release", () => {
  assert.ok(
    /^ {2}parse5@8\.1\.1:$/m.test(lock),
    "parse5 8.1.1 package entry missing",
  );
  assert.ok(
    /^ {6}parse5: 8\.1\.1$/m.test(lock),
    "jsdom snapshot does not resolve parse5 8.1.1",
  );
  assert.ok(
    !/^ {2}parse5@8\.0\.1:$/m.test(lock),
    "vulnerable parse5 8.0.1 still present",
  );
});
