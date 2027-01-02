#!/usr/bin/env node
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

// License notice and metadata check.
//
// Fails when a required notice is missing from the source tree or from the
// metadata that ships with packages and images. The notices follow the
// owner-approved license decisions of 2026-12-02:
//   - NOTICE at the repository root: the copyright holder (AI Republic, Inc.),
//     the project license, the upstream Plane notice verbatim, the bundled
//     third-party components and every file with a third-party header;
//   - an AGPL-3.0-only license field in the package manifests (package.json
//     and Cargo.toml), and the Rust authors line;
//   - "AGPL-3.0-only" as the only spelling of the project license, in
//     manifests and in SPDX ids;
//   - the OCI license and vendor labels on every image the shared build
//     action produces;
//   - no "TODO(counsel)" left anywhere.
//
// Frozen-fallback manifests are checked too: correcting their license id is
// a metadata fix the freeze allows.
//
// Usage: node .github/scripts/check-license-notices.mjs   (exit 1 lists every gap)
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const PROJECT_LICENSE = "AGPL-3.0-only";
export const RUST_AUTHORS = "AI Republic, Inc. and contributors";
export const IMAGE_VENDOR = "AI Republic, Inc.";
// The upstream notice, exactly as Plane publishes it (COPYRIGHT.txt at
// https://github.com/makeplane/plane).
export const UPSTREAM_NOTICE = "Copyright (c) 2023-present Plane Software, Inc. and contributors";

// The new system's manifests (rust-api/ crates and package.json, apps/web_new,
// packages/kit, packages/api-client) get their license fields and authors in a
// separate new-system PR, because the two systems never share a PR. They join
// the lists below in a follow-up once that PR has merged; until then they are
// not checked.
export const NEW_SYSTEM_PATHS = ["rust-api/", "apps/web_new/", "packages/kit/", "packages/api-client/"];

// Manifests that must declare the project license.
export const ACTIVE_PACKAGE_JSON = [
  "package.json",
  "apps/live/package.json",
  ".github/scripts/package.json",
  "skill/package.json",
  "apps/api/package.json",
  "apps/web/package.json",
  "apps/admin/package.json",
  "apps/space/package.json",
];

// Workspace roots and standalone crates whose packages must declare the
// project license, directly or through `license.workspace = true`.
export const CARGO_ROOTS = ["runner", "opendash-ipc", "desktop/src-tauri"];

// Text NOTICE must contain. Each entry is [what it proves, pattern].
export const NOTICE_REQUIREMENTS = [
  ["names the copyright holder (AI Republic, Inc.)", /Copyright \(c\) AI Republic, Inc\. and contributors/],
  ["names the project license", /AGPL-3\.0-only/],
  ["points at the license text", /LICENSE\.txt/],
  ["reproduces the upstream Plane copyright notice verbatim", { test: (t) => t.includes(UPSTREAM_NOTICE) }],
  ["links the upstream project", /github\.com\/makeplane\/plane/],
  ["lists the bundled Open Dash Agent (Codex, Apache-2.0) and its NOTICE", /Codex[\s\S]*Apache-2\.0[\s\S]*NOTICE/],
  [
    "lists bwrap (LGPL-2.0-or-later) with its license text and source offer",
    /bwrap[\s\S]*LGPL-2\.0-or-later[\s\S]*bwrap\.COPYING[\s\S]*source offer/,
  ],
  ["notes the third-party license inventory", /third-party license inventory/i],
];

// Files that keep a third-party copyright or license header. Each is listed in
// NOTICE; a new one must be added both here and there.
export const THIRD_PARTY_HEADER_FILES = [
  ".github/workflows/release.yml",
  "apps/web/public/sw.js",
  "apps/web/public/workbox-9f2f79cf.js",
  "runner/wix/main.wxs",
];

// Files allowed to mention the patterns this check looks for: the check itself.
const SELF = [".github/scripts/check-license-notices.mjs", ".github/scripts/check-license-notices.test.mjs"];

export const IMAGE_BUILD_ACTION = ".github/actions/build-image/action.yml";
export const IMAGE_LICENSE_LABEL = `org.opencontainers.image.licenses=${PROJECT_LICENSE}`;
export const IMAGE_VENDOR_LABEL = `org.opencontainers.image.vendor=${IMAGE_VENDOR}`;

export function checkNotice(text) {
  if (text === null) return ["NOTICE: missing at the repository root"];
  return [
    ...NOTICE_REQUIREMENTS.filter(([, re]) => !re.test(text)).map(([what]) => `NOTICE: ${what}`),
    ...THIRD_PARTY_HEADER_FILES.filter((f) => !text.includes(f)).map(
      (f) => `NOTICE: lists the third-party header in ${f}`
    ),
  ];
}

// `files` are the tracked files that still contain "TODO(counsel)".
export function checkNoCounselTodo(files) {
  return files.map((f) => `${f}: still has a TODO(counsel)`);
}

// A manifest that declares any AGPL license must spell it AGPL-3.0-only.
export function checkDeclaredLicense(file, text) {
  const license = JSON.parse(text).license;
  if (typeof license !== "string" || !license.startsWith("AGPL") || license === PROJECT_LICENSE) return [];
  return [`${file}: license is ${JSON.stringify(license)}, expected "${PROJECT_LICENSE}"`];
}

const SPDX_AGPL = /SPDX-License-Identifier:\s*(AGPL-[0-9.]+(?:-only|-or-later|\+)?)/g;

export function checkSpdx(file, text) {
  return [...text.matchAll(SPDX_AGPL)]
    .filter((m) => m[1] !== PROJECT_LICENSE)
    .map((m) => `${file}: SPDX id ${m[1]}, expected ${PROJECT_LICENSE}`);
}

export function checkPackageJson(file, text) {
  if (text === null) return [`${file}: missing`];
  const license = JSON.parse(text).license;
  if (license === PROJECT_LICENSE) return [];
  return [`${file}: license is ${JSON.stringify(license ?? null)}, expected "${PROJECT_LICENSE}"`];
}

// The value of `key = "..."` inside the TOML table `table` ("" is the top level).
// A small reader for the flat manifests in this repo, not a TOML parser.
export function tomlString(text, table, key) {
  let current = "";
  for (const raw of text.split("\n")) {
    const line = raw.trim();
    const header = line.match(/^\[([^\]]+)\]$/);
    if (header) {
      current = header[1].trim();
      continue;
    }
    if (current !== table) continue;
    const m = line.match(/^([A-Za-z0-9_.-]+)\s*=\s*(.+)$/);
    if (m && m[1] === key) {
      const value = m[2].replace(/\s+#.*$/, "").trim();
      if (value === "true" || value === "false") return value === "true";
      const s = value.match(/^"([^"]*)"$/);
      return s ? s[1] : value;
    }
  }
  return undefined;
}

// `workspaceText` is the workspace root manifest, or null for a standalone crate.
function packageField(text, workspaceText, key) {
  const value = tomlString(text, "package", key);
  if (value !== undefined) return value;
  if (tomlString(text, "package", `${key}.workspace`) === true && workspaceText) {
    return tomlString(workspaceText, "workspace.package", key);
  }
  return undefined;
}

export function checkCargoManifest(file, text, workspaceText) {
  if (tomlString(text, "package", "name") === undefined) return []; // virtual manifest
  const problems = [];
  const license = packageField(text, workspaceText, "license");
  if (license !== PROJECT_LICENSE) {
    problems.push(`${file}: license is ${JSON.stringify(license ?? null)}, expected "${PROJECT_LICENSE}"`);
  }
  const authors = packageField(text, workspaceText, "authors");
  if (typeof authors !== "string" || !authors.includes(JSON.stringify(RUST_AUTHORS))) {
    problems.push(`${file}: authors is ${authors ?? "missing"}, expected to include ${JSON.stringify(RUST_AUTHORS)}`);
  }
  return problems;
}

export function checkImageAction(text) {
  if (text === null) return [`${IMAGE_BUILD_ACTION}: missing`];
  return [IMAGE_LICENSE_LABEL, IMAGE_VENDOR_LABEL]
    .filter((label) => !text.includes(label))
    .map((label) => `${IMAGE_BUILD_ACTION}: no ${label} label`);
}

// Tracked files (outside this check) whose text matches `pattern` (git grep -E).
function grepTracked(root, pattern) {
  try {
    return execFileSync("git", ["grep", "-l", "-I", "-E", pattern, "--", ".", ...SELF.map((f) => `:!${f}`)], {
      cwd: root,
      encoding: "utf8",
    })
      .split("\n")
      .filter(Boolean);
  } catch (error) {
    if (error.status === 1) return []; // no match
    throw error;
  }
}

const isNewSystem = (file) => NEW_SYSTEM_PATHS.some((p) => file.startsWith(p));

function readOrNull(root, file) {
  try {
    return readFileSync(path.join(root, file), "utf8");
  } catch {
    return null;
  }
}

export function checkRepo(root) {
  const problems = [];
  problems.push(...checkNotice(readOrNull(root, "NOTICE")));
  problems.push(...checkNoCounselTodo(grepTracked(root, "TODO\\(counsel\\)")));
  for (const file of ACTIVE_PACKAGE_JSON) problems.push(...checkPackageJson(file, readOrNull(root, file)));

  const lsFiles = (pattern) =>
    execFileSync("git", ["ls-files", "-z", "--", pattern], { cwd: root, encoding: "utf8" }).split("\0").filter(Boolean);

  for (const file of lsFiles("*package.json")) {
    if (isNewSystem(file) || file.includes("/fixtures/") || ACTIVE_PACKAGE_JSON.includes(file)) continue;
    const text = readOrNull(root, file);
    if (text !== null) problems.push(...checkDeclaredLicense(file, text));
  }

  for (const file of grepTracked(root, "SPDX-License-Identifier:[[:space:]]*AGPL")) {
    if (isNewSystem(file)) continue;
    const text = readOrNull(root, file);
    if (text !== null) problems.push(...checkSpdx(file, text));
  }

  const tracked = lsFiles("*Cargo.toml");
  for (const cargoRoot of CARGO_ROOTS) {
    const workspaceFile = `${cargoRoot}/Cargo.toml`;
    const workspaceText = readOrNull(root, workspaceFile);
    for (const file of tracked.filter((f) => f === workspaceFile || f.startsWith(`${cargoRoot}/`))) {
      if (file.includes("/tests/fixtures/")) continue;
      const text = readOrNull(root, file);
      if (text === null) continue;
      problems.push(...checkCargoManifest(file, text, workspaceText));
    }
  }

  problems.push(...checkImageAction(readOrNull(root, IMAGE_BUILD_ACTION)));
  return problems;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");
  const problems = checkRepo(root);
  if (problems.length > 0) {
    for (const p of problems) console.error(p);
    console.error(`\nlicense notice check: ${problems.length} missing notice(s).`);
    process.exit(1);
  }
  console.log(
    "license notice check: NOTICE, manifest license and authors fields, SPDX ids and image labels are in place."
  );
}
