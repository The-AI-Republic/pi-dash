#!/usr/bin/env node
// Copyright (c) Pi Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Pinned runner release check (src/shared/lib/runnerRelease.ts). Every
// runner install command and download link on the site points at one
// runner release tag. This check reads that release from GitHub and fails
// when:
//   - the release is not published, or is a draft or a prerelease;
//   - it lacks an asset the site links to or relies on: the verifying
//     install.sh / install.ps1, the MSI, or the signed manifest and its
//     Sigstore bundle;
//   - a wrapper is not stamped with this exact tag (an unstamped source-tree
//     copy, or one from another release);
//   - a newer signed runner release is published, so the pin is stale and
//     users would miss its fixes until someone bumps it.
// It does not check the manifest's signature itself: the
// web-new-runner-release workflow runs release/verify/release_manifest.py
// over the downloaded assets after this passes.
//
// Usage: node checks/check-runner-release.mjs [--download DIR]
//   --download DIR  also save the required assets into DIR for that step.
// Reads GITHUB_TOKEN when set (higher API rate limit). Network only; not
// part of `pnpm check`.

import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

export const REPOSITORY = "The-AI-Republic/pi-dash";

export const MANIFEST = "release-manifest.json";

/** Assets the site links to or that make the pinned install verifiable. */
export const REQUIRED_ASSETS = [
  "install.sh",
  "install.ps1",
  "pidash-x86_64-pc-windows-msvc.msi",
  MANIFEST,
  `${MANIFEST}.sigstore.json`,
];

const TAG_PATTERN = /^pidash-v(\d+)\.(\d+)\.(\d+)$/;

/** How each wrapper spells its stamped tag (runner/install.sh, runner/install.ps1). */
const STAMPS = {
  "install.sh": (tag) => `RELEASE_TAG='${tag}'`,
  "install.ps1": (tag) => `$releaseTag = '${tag}'`,
};

const BUMP_HINT =
  "Bump RUNNER_RELEASE_TAG in apps/web_new/src/shared/lib/runnerRelease.ts (and the other places its comment lists).";

/** The pinned tag, read from the source of src/shared/lib/runnerRelease.ts. */
export function readPinnedTag(source) {
  const match = /export const RUNNER_RELEASE_TAG = "([^"]+)";/.exec(source);
  if (!match || !TAG_PATTERN.test(match[1])) {
    throw new Error("RUNNER_RELEASE_TAG must be one exact runner tag (pidash-vX.Y.Z)");
  }
  return match[1];
}

function version(tag) {
  const match = TAG_PATTERN.exec(tag);
  return match ? match.slice(1).map(Number) : null;
}

function newer(a, b) {
  for (let index = 0; index < 3; index++) {
    if (a[index] !== b[index]) return a[index] > b[index];
  }
  return false;
}

function isSignedRunnerRelease(entry) {
  return (
    !entry.draft &&
    !entry.prerelease &&
    version(entry.tag_name) !== null &&
    entry.assets.some((asset) => asset.name === `${MANIFEST}.sigstore.json`)
  );
}

/**
 * Problems with the pinned release, from GitHub's release objects.
 * `release` is the pinned tag's release (null when not published);
 * `releases` is the repository's recent releases.
 */
export function evaluateRelease({ tag, release, releases }) {
  if (!release) {
    return [`Pinned runner release ${tag} is not published: every install link on the site returns 404.`];
  }
  const problems = [];
  if (release.draft) problems.push(`Pinned runner release ${tag} is a draft.`);
  if (release.prerelease) problems.push(`Pinned runner release ${tag} is a prerelease.`);
  const names = new Set(release.assets.map((asset) => asset.name));
  for (const name of REQUIRED_ASSETS) {
    if (!names.has(name)) problems.push(`Pinned runner release ${tag} has no ${name}.`);
  }
  const pinned = version(tag);
  const latest = releases
    .filter(isSignedRunnerRelease)
    .map((entry) => ({ tag: entry.tag_name, version: version(entry.tag_name) }))
    .filter((entry) => newer(entry.version, pinned))
    .sort((a, b) => (newer(a.version, b.version) ? -1 : 1))[0];
  if (latest) {
    problems.push(
      `A newer signed runner release, ${latest.tag}, is published; the site still pins ${tag}. ${BUMP_HINT}`
    );
  }
  return problems;
}

/** Problems with a downloaded wrapper's stamp. */
export function findStampProblems(name, text, tag) {
  if (text.includes("@PIDASH_")) {
    return [`${name} in ${tag} still carries @PIDASH_…@ placeholders: it is the unstamped source-tree copy.`];
  }
  const stamp = STAMPS[name];
  if (stamp && !text.includes(stamp(tag))) {
    return [`${name} in ${tag} is not stamped with ${tag}.`];
  }
  return [];
}

async function github(path) {
  const headers = { Accept: "application/vnd.github+json", "User-Agent": "pidash-runner-release-check" };
  if (process.env.GITHUB_TOKEN) headers.Authorization = `Bearer ${process.env.GITHUB_TOKEN}`;
  const response = await fetch(`https://api.github.com/repos/${REPOSITORY}${path}`, { headers });
  if (response.status === 404) return null;
  if (!response.ok) throw new Error(`GitHub API ${path}: HTTP ${response.status}`);
  return response.json();
}

async function download(tag, name) {
  const url = `https://github.com/${REPOSITORY}/releases/download/${tag}/${name}`;
  const response = await fetch(url, { redirect: "follow" });
  if (!response.ok) throw new Error(`${url}: HTTP ${response.status}`);
  return Buffer.from(await response.arrayBuffer());
}

export async function main(argv = process.argv.slice(2)) {
  const downloadIndex = argv.indexOf("--download");
  const downloadDir = downloadIndex >= 0 ? argv[downloadIndex + 1] : null;
  const here = dirname(fileURLToPath(import.meta.url));
  const tag = readPinnedTag(readFileSync(join(here, "../src/shared/lib/runnerRelease.ts"), "utf8"));

  const release = await github(`/releases/tags/${tag}`);
  const releases = (await github("/releases?per_page=100")) ?? [];
  const problems = evaluateRelease({ tag, release, releases });

  if (release && problems.every((problem) => !problem.includes(" has no "))) {
    if (downloadDir) mkdirSync(downloadDir, { recursive: true });
    for (const name of REQUIRED_ASSETS) {
      if (!STAMPS[name] && !downloadDir) continue;
      const bytes = await download(tag, name);
      if (STAMPS[name]) problems.push(...findStampProblems(name, bytes.toString("utf8"), tag));
      if (downloadDir) writeFileSync(join(downloadDir, name), bytes);
    }
  }

  if (problems.length > 0) {
    for (const problem of problems) console.error(`✗ ${problem}`);
    return 1;
  }
  console.log(
    `✓ ${tag} is published with ${REQUIRED_ASSETS.join(", ")}, its wrappers are stamped with ${tag}, and it is the newest signed runner release.`
  );
  return 0;
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  main().then(
    (code) => process.exit(code),
    (error) => {
      console.error(`✗ ${error.message}`);
      process.exit(1);
    }
  );
}
