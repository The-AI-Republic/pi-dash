// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

// Tests for the license notice check. Run with:
//   node --test .github/scripts/check-license-notices.test.mjs
import { test } from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import path from "node:path";

import {
  THIRD_PARTY_HEADER_FILES,
  checkCargoManifest,
  checkDeclaredLicense,
  checkImageAction,
  checkNotice,
  checkPackageJson,
  checkRepo,
  checkSpdx,
  checkNoCounselTodo,
  tomlString,
} from "./check-license-notices.mjs";

const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");

const GOOD_NOTICE =
  "Copyright (c) AI Republic, Inc. and contributors\n" +
  "Licensed AGPL-3.0-only, see LICENSE.txt.\n" +
  "Copyright (c) 2023-present Plane Software, Inc. and contributors\n" +
  "https://github.com/makeplane/plane\n" +
  "Bundles Codex under Apache-2.0; the Codex NOTICE ships next to it.\n" +
  "bwrap is LGPL-2.0-or-later; see bwrap.COPYING and the written source offer.\n" +
  "A third-party license inventory follows in a later release.\n" +
  THIRD_PARTY_HEADER_FILES.join("\n") +
  "\n";

test("NOTICE must exist and carry every owner-approved notice", () => {
  assert.deepEqual(checkNotice(null), ["NOTICE: missing at the repository root"]);
  assert.deepEqual(checkNotice(GOOD_NOTICE), []);
  // Every requirement is independently enforced.
  assert.ok(checkNotice("nothing useful").length >= 8 + THIRD_PARTY_HEADER_FILES.length);
  for (const [missing, expected] of [
    ["Copyright (c) AI Republic, Inc. and contributors\n", "NOTICE: names the copyright holder (AI Republic, Inc.)"],
    [
      "Copyright (c) 2023-present Plane Software, Inc. and contributors\n",
      "NOTICE: reproduces the upstream Plane copyright notice verbatim",
    ],
    [
      "A third-party license inventory follows in a later release.\n",
      "NOTICE: notes the third-party license inventory",
    ],
  ]) {
    assert.ok(checkNotice(GOOD_NOTICE.replace(missing, "")).includes(expected), expected);
  }
  assert.ok(
    checkNotice(GOOD_NOTICE.replace("runner/wix/main.wxs\n", "")).includes(
      "NOTICE: lists the third-party header in runner/wix/main.wxs"
    )
  );
});

test("no TODO(counsel) is left anywhere", () => {
  assert.deepEqual(checkNoCounselTodo([]), []);
  assert.deepEqual(checkNoCounselTodo(["NOTICE"]), ["NOTICE: still has a TODO(counsel)"]);
});

test("package.json must declare AGPL-3.0-only exactly", () => {
  assert.deepEqual(checkPackageJson("a/package.json", '{"license":"AGPL-3.0-only"}'), []);
  for (const bad of ['{"license":"AGPL-3.0"}', '{"license":"AGPL-3.0-or-later"}', '{"name":"x"}']) {
    assert.equal(checkPackageJson("a/package.json", bad).length, 1, bad);
  }
  assert.deepEqual(checkPackageJson("a/package.json", null), ["a/package.json: missing"]);
});

test("any manifest that declares an AGPL license must say AGPL-3.0-only", () => {
  assert.deepEqual(checkDeclaredLicense("a/package.json", '{"name":"x"}'), [], "no license field is not this rule");
  assert.deepEqual(checkDeclaredLicense("a/package.json", '{"license":"MIT"}'), [], "a third-party license is kept");
  assert.deepEqual(checkDeclaredLicense("a/package.json", '{"license":"AGPL-3.0-only"}'), []);
  assert.equal(checkDeclaredLicense("a/package.json", '{"license":"AGPL-3.0"}').length, 1);
  assert.equal(checkDeclaredLicense("a/package.json", '{"license":"AGPL-3.0-or-later"}').length, 1);
});

test("SPDX ids for the project license are AGPL-3.0-only", () => {
  assert.deepEqual(checkSpdx("a.py", "# SPDX-License-Identifier: AGPL-3.0-only\n"), []);
  assert.deepEqual(checkSpdx("a.py", "# SPDX-License-Identifier: MIT or Apache-2.0\n"), []);
  assert.equal(checkSpdx("a.py", "# SPDX-License-Identifier: AGPL-3.0\n").length, 1);
  assert.equal(checkSpdx("a.ts", "// SPDX-License-Identifier: AGPL-3.0-or-later\n").length, 1);
});

test("reads string and boolean values from a TOML table", () => {
  const text = '[package]\nname = "x"\nlicense.workspace = true\n\n[workspace.package]\nlicense = "MIT" # note\n';
  assert.equal(tomlString(text, "package", "name"), "x");
  assert.equal(tomlString(text, "package", "license.workspace"), true);
  assert.equal(tomlString(text, "workspace.package", "license"), "MIT");
  assert.equal(tomlString(text, "package", "license"), undefined);
});

test("Cargo.toml must declare AGPL-3.0-only and the authors line, directly or through the workspace", () => {
  const ws =
    '[workspace]\nmembers = ["a"]\n\n[workspace.package]\nlicense = "AGPL-3.0-only"\n' +
    'authors = ["AI Republic, Inc. and contributors"]\n';
  const direct = '[package]\nname = "a"\nlicense = "AGPL-3.0-only"\nauthors = ["AI Republic, Inc. and contributors"]\n';
  const inherited = '[package]\nname = "a"\nlicense.workspace = true\nauthors.workspace = true\n';
  assert.deepEqual(checkCargoManifest("Cargo.toml", ws, ws), [], "a virtual manifest has no package");
  assert.deepEqual(checkCargoManifest("a/Cargo.toml", direct, null), []);
  assert.deepEqual(checkCargoManifest("a/Cargo.toml", inherited, ws), []);
  assert.equal(checkCargoManifest("a/Cargo.toml", '[package]\nname = "a"\nauthors.workspace = true\n', ws).length, 1);
  assert.equal(checkCargoManifest("a/Cargo.toml", inherited, "[workspace]\n").length, 2);
  assert.deepEqual(
    checkCargoManifest(
      "a/Cargo.toml",
      '[package]\nname = "a"\nlicense = "AGPL-3.0-only"\nauthors = ["AI Republic"]\n',
      null
    ),
    ['a/Cargo.toml: authors is ["AI Republic"], expected to include "AI Republic, Inc. and contributors"']
  );
});

test("the shared image build action must set the OCI license and vendor labels", () => {
  const both =
    "labels: |\n  org.opencontainers.image.licenses=AGPL-3.0-only\n  org.opencontainers.image.vendor=AI Republic, Inc.\n";
  assert.deepEqual(checkImageAction(both), []);
  assert.equal(checkImageAction("labels: |\n  org.opencontainers.image.source=x\n").length, 2);
  assert.equal(checkImageAction("labels: |\n  org.opencontainers.image.licenses=AGPL-3.0-only\n").length, 1);
});

test("the repository carries every required notice", () => {
  assert.deepEqual(checkRepo(repoRoot), []);
});
