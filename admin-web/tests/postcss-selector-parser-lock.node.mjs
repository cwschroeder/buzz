import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

// Guards GHSA-67xj-gfww-g738: postcss-selector-parser 6.1.5 has quadratic
// selector parsing; the lockfile must stay on the fixed 6.1.6 resolution.
const root = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const lock = readFileSync(resolve(root, "pnpm-lock.yaml"), "utf8");
const workspace = readFileSync(resolve(root, "pnpm-workspace.yaml"), "utf8");

test("lockfile resolves postcss-selector-parser to the fixed 6.1.6 release", () => {
  assert.ok(
    /^ {2}postcss-selector-parser@6\.1\.6:$/m.test(lock),
    "postcss-selector-parser 6.1.6 package entry missing",
  );
  assert.ok(
    /^ {6}postcss-selector-parser: 6\.1\.6$/m.test(lock),
    "typography snapshot does not resolve postcss-selector-parser 6.1.6",
  );
  assert.ok(
    !/^ {2}postcss-selector-parser@6\.1\.5:$/m.test(lock),
    "vulnerable postcss-selector-parser 6.1.5 still present",
  );
  assert.match(
    workspace,
    /^\s+"postcss-selector-parser@6\.0\.10": 6\.1\.6\b/m,
    "workspace override does not pin postcss-selector-parser 6.1.6",
  );
});
