import assert from "node:assert/strict";
import { test } from "node:test";

import { notes } from "./notes.mjs";

test("tells what's new in this version and no other", () => {
  const cargo = '[package]\nname = "gremlin"\nversion = "0.2.0"\n\n[dependencies]\nother = { version = "9" }\n';
  const changes = "# Changes\n\n## 0.2.0\n\nNew:\n\n### Attacks\n\nMore.\n\n## 0.1.0\n\nThe first.\n";
  assert.equal(notes("v0.2.0", cargo, changes), "New:\n\n### Attacks\n\nMore.");
  assert.throws(() => notes("v0.1.0", cargo, changes), /Cargo\.toml says 0\.2\.0/);
  assert.throws(() => notes("v0.2.0", cargo, "# Changes\n\n## 0.2.0\n\n## 0.1.0\n\nThe first.\n"), /says nothing about 0\.2\.0/);
  assert.throws(() => notes("v0.2.0", cargo, "# Changes\n\n## 0.2.0"), /says nothing about 0\.2\.0/);
  assert.throws(() => notes("v0.2.0", cargo, "# Changes\n\n## 0.2.0-beta\n\nAlmost.\n"), /says nothing about 0\.2\.0/);
});
