// Copyright (c) Pi Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

// Tests for the license notice check. Run with:
//   node --test .github/scripts/check-license-notices.test.mjs
import { test } from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import path from "node:path";

import {
  checkCargoManifest,
  checkImageAction,
  checkNotice,
  checkPackageJson,
  checkRepo,
  tomlString,
} from "./check-license-notices.mjs";

const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");

test("NOTICE must exist and carry the license, upstream attribution and bundled components", () => {
  assert.deepEqual(checkNotice(null), ["NOTICE: missing at the repository root"]);
  assert.equal(checkNotice("nothing useful").length, 4);
  const good =
    "Licensed AGPL-3.0-only, see LICENSE.txt.\n" +
    "Based on https://github.com/makeplane/plane\n" +
    "Bundles Codex under Apache-2.0.\n";
  assert.deepEqual(checkNotice(good), []);
});

test("package.json must declare AGPL-3.0-only exactly", () => {
  assert.deepEqual(checkPackageJson("a/package.json", '{"license":"AGPL-3.0-only"}'), []);
  for (const bad of ['{"license":"AGPL-3.0"}', '{"license":"AGPL-3.0-or-later"}', '{"name":"x"}']) {
    assert.equal(checkPackageJson("a/package.json", bad).length, 1, bad);
  }
  assert.deepEqual(checkPackageJson("a/package.json", null), ["a/package.json: missing"]);
});

test("reads string and boolean values from a TOML table", () => {
  const text = '[package]\nname = "x"\nlicense.workspace = true\n\n[workspace.package]\nlicense = "MIT" # note\n';
  assert.equal(tomlString(text, "package", "name"), "x");
  assert.equal(tomlString(text, "package", "license.workspace"), true);
  assert.equal(tomlString(text, "workspace.package", "license"), "MIT");
  assert.equal(tomlString(text, "package", "license"), undefined);
});

test("Cargo.toml must declare AGPL-3.0-only, directly or through the workspace", () => {
  const ws = '[workspace]\nmembers = ["a"]\n\n[workspace.package]\nlicense = "AGPL-3.0-only"\n';
  assert.deepEqual(checkCargoManifest("Cargo.toml", ws, ws), [], "a virtual manifest has no package");
  assert.deepEqual(checkCargoManifest("a/Cargo.toml", '[package]\nname = "a"\nlicense = "AGPL-3.0-only"\n', null), []);
  assert.deepEqual(checkCargoManifest("a/Cargo.toml", '[package]\nname = "a"\nlicense.workspace = true\n', ws), []);
  assert.equal(checkCargoManifest("a/Cargo.toml", '[package]\nname = "a"\n', ws).length, 1);
  assert.equal(
    checkCargoManifest("a/Cargo.toml", '[package]\nname = "a"\nlicense.workspace = true\n', "[workspace]\n").length,
    1
  );
});

test("the shared image build action must set the OCI license label", () => {
  assert.equal(checkImageAction("labels: |\n  org.opencontainers.image.source=x\n").length, 1);
  assert.deepEqual(checkImageAction("labels: |\n  org.opencontainers.image.licenses=AGPL-3.0-only\n"), []);
});

test("the repository carries every required notice", () => {
  assert.deepEqual(checkRepo(repoRoot), []);
});
