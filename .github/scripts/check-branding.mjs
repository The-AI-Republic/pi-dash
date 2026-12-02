#!/usr/bin/env node
/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */

// User-facing branding check.
//
// Pi Dash started as a fork of an upstream open-source tracker. Its product
// name must not reach users through UI text, email templates or install and
// run scripts. Legal notices are deliberately out of reach of this check:
// license and copyright files, READMEs (which carry the attribution) and any
// line that is a copyright, SPDX or license statement are never reported, so
// fixing a hit never means editing a notice. Notice changes go through counsel.
//
// Usage: node .github/scripts/check-branding.mjs   (exit 1 lists every hit)
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

// The upstream name in any capitalisation that starts with a capital P
// ("Plane", "PLANE", "PLane"), so the ordinary word "plane" ("control plane",
// "a different plane") is not a hit. Plus the upstream host and image owner.
const BRAND_PATTERNS = [/\bP[Ll][Aa][Nn][Ee]\b/, /\bplane\.so\b/i, /\bmakeplane\b/i];

// A line that states copyright or licensing is a legal notice.
const LEGAL_NOTICE = /copyright|\(c\)|©|spdx-license-identifier|\blicen[cs]ed?\b/i;

// Files that hold legal notices or attribution, wherever they live.
const LEGAL_FILE = /(^|\/)(LICEN[CS]E|COPYRIGHT|NOTICE|README)([._-][^/]*)?$/i;

// UI text: the web apps, shared UI packages and the email templates.
const UI_ROOTS = [
  "apps/web/",
  "apps/web_new/",
  "apps/admin/",
  "apps/space/",
  "apps/live/",
  "packages/",
  "apps/api/templates/",
];
const UI_EXTENSIONS = new Set([".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".json", ".html", ".svg", ".webmanifest"]);
// Developer tooling inside the UI roots that has to name upstream code.
const UI_EXCLUDES = ["apps/web_new/checks/"];

// Scripts users run to install, start or operate Pi Dash.
const SCRIPT_EXTENSIONS = new Set([".sh", ".bash", ".ps1"]);
const SCRIPT_EXCLUDES = ["rust-api/"];

export function findBrandingHits(line) {
  return BRAND_PATTERNS.filter((re) => re.test(line));
}

export function isLegalNotice(line) {
  return LEGAL_NOTICE.test(line);
}

export function inScope(file) {
  if (LEGAL_FILE.test(file)) return false;
  const ext = path.extname(file).toLowerCase();
  if (SCRIPT_EXTENSIONS.has(ext)) return !SCRIPT_EXCLUDES.some((p) => file.startsWith(p));
  if (!UI_EXTENSIONS.has(ext)) return false;
  if (UI_EXCLUDES.some((p) => file.startsWith(p))) return false;
  return UI_ROOTS.some((p) => file.startsWith(p));
}

export function scanFile(file, content) {
  const hits = [];
  content.split("\n").forEach((text, i) => {
    if (findBrandingHits(text).length > 0 && !isLegalNotice(text)) {
      hits.push({ file, line: i + 1, text: text.trim() });
    }
  });
  return hits;
}

export function scanRepo(root) {
  const files = execFileSync("git", ["ls-files", "-z"], { cwd: root, encoding: "utf8" })
    .split("\0")
    .filter((f) => f && inScope(f));
  const hits = [];
  for (const file of files) {
    let content;
    try {
      content = readFileSync(path.join(root, file), "utf8");
    } catch {
      continue; // listed but absent (sparse checkout, deleted in the work tree)
    }
    hits.push(...scanFile(file, content));
  }
  return { files: files.length, hits };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");
  const { files, hits } = scanRepo(root);
  if (hits.length > 0) {
    for (const h of hits) console.error(`${h.file}:${h.line}: ${h.text}`);
    console.error(
      `\nbranding check: ${hits.length} upstream branding hit(s) in UI text or scripts. ` +
        "Use Pi Dash naming; legal notices are never reported and must not be edited to pass."
    );
    process.exit(1);
  }
  console.log(`branding check: no upstream branding in ${files} UI and script files.`);
}
