#!/usr/bin/env node
// Copyright (c) Pi Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

// License notice and metadata check.
//
// Fails when a required notice is missing from the source tree or from the
// metadata that ships with packages and images:
//   - NOTICE at the repository root, with the project license, the upstream
//     attribution and the bundled third-party components;
//   - an AGPL-3.0-only license field in every active package manifest
//     (package.json and Cargo.toml);
//   - the OCI license label on every image the shared build action produces.
//
// It only checks that notices are present. It never decides what they say:
// the wording of NOTICE, the copyright holder line and every item marked
// "TODO(counsel)" are legal decisions and change only with counsel's sign-off.
//
// The frozen fallback (the Django backend, the legacy frontends and the old
// shared packages) is out of scope: those manifests are not edited here.
//
// Usage: node .github/scripts/check-license-notices.mjs   (exit 1 lists every gap)
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const PROJECT_LICENSE = "AGPL-3.0-only";

// Manifests that must declare the project license.
//
// The new system's manifests (rust-api/ crates and package.json, apps/web_new,
// packages/kit, packages/api-client) get their license fields in a separate
// new-system PR, because the two systems never share a PR. They join these
// lists in a follow-up once that PR has merged; until then they are not checked.
export const ACTIVE_PACKAGE_JSON = ["package.json", "apps/live/package.json", ".github/scripts/package.json"];

// Workspace roots and standalone crates whose packages must declare the
// project license, directly or through `license.workspace = true`.
export const CARGO_ROOTS = ["runner", "pidash-ipc", "desktop/src-tauri"];

// Text NOTICE must contain. Each entry is [what it proves, pattern].
export const NOTICE_REQUIREMENTS = [
  ["names the project license", /AGPL-3\.0-only/],
  ["points at the license text", /LICENSE\.txt/],
  ["attributes the upstream project", /github\.com\/makeplane\/plane/],
  ["lists the bundled Pi Dash Agent (Codex, Apache-2.0)", /Codex[\s\S]*Apache-2\.0/],
];

export const IMAGE_BUILD_ACTION = ".github/actions/build-image/action.yml";
export const IMAGE_LICENSE_LABEL = `org.opencontainers.image.licenses=${PROJECT_LICENSE}`;

export function checkNotice(text) {
  if (text === null) return ["NOTICE: missing at the repository root"];
  return NOTICE_REQUIREMENTS.filter(([, re]) => !re.test(text)).map(([what]) => `NOTICE: ${what}`);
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
export function checkCargoManifest(file, text, workspaceText) {
  if (tomlString(text, "package", "name") === undefined) return []; // virtual manifest
  let license = tomlString(text, "package", "license");
  if (license === undefined && tomlString(text, "package", "license.workspace") === true && workspaceText) {
    license = tomlString(workspaceText, "workspace.package", "license");
  }
  if (license === PROJECT_LICENSE) return [];
  return [`${file}: license is ${JSON.stringify(license ?? null)}, expected "${PROJECT_LICENSE}"`];
}

export function checkImageAction(text) {
  if (text === null) return [`${IMAGE_BUILD_ACTION}: missing`];
  return text.includes(IMAGE_LICENSE_LABEL) ? [] : [`${IMAGE_BUILD_ACTION}: no ${IMAGE_LICENSE_LABEL} label`];
}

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
  for (const file of ACTIVE_PACKAGE_JSON) problems.push(...checkPackageJson(file, readOrNull(root, file)));

  const tracked = execFileSync("git", ["ls-files", "-z", "--", "*Cargo.toml"], { cwd: root, encoding: "utf8" })
    .split("\0")
    .filter(Boolean);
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
  console.log("license notice check: NOTICE, manifest license fields and image labels are present.");
}
