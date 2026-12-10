// Tests for check-release-version.mjs.
// Run: npm ci --prefix .github/scripts && node --test .github/scripts/check-release-version.test.mjs
import { test } from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { releaseVersionError } from "./check-release-version.mjs";

const script = join(dirname(fileURLToPath(import.meta.url)), "check-release-version.mjs");

test("accepts a release version that matches package.json", () => {
  assert.equal(releaseVersionError("v1.4.0", "1.4.0"), null);
  assert.equal(releaseVersionError("v1.4.0-rc-1", "1.4.0-rc-1"), null);
  // RELEASING.md documents dotted prerelease suffixes; they are valid Docker tags.
  assert.equal(releaseVersionError("v1.4.0-beta.2", "1.4.0-beta.2"), null);
});

test("rejects a version that does not match package.json", () => {
  assert.match(releaseVersionError("v1.4.0", "1.3.0"), /1\.4\.0.*1\.3\.0/);
  assert.match(releaseVersionError("v1.4.0-rc.1", "1.4.0"), /1\.4\.0-rc\.1/);
});

test("rejects a version the release cannot publish unchanged as a Docker tag and git tag", () => {
  // `+` is not allowed in a Docker tag; the release must not rewrite it.
  assert.match(releaseVersionError("v1.4.3+12", "1.4.3+12"), /not a valid release version/);
  assert.match(releaseVersionError("platform-v1.4.3+12", "1.4.3+12"), /not a valid release version/);
  // The release publishes exactly this value, so a prefix is not stripped.
  assert.match(releaseVersionError("platform-v1.4.0", "1.4.0"), /not a valid release version/);
  assert.match(releaseVersionError("1.4.0", "1.4.0"), /not a valid release version/);
  assert.match(releaseVersionError("v1.4.0_1", "1.4.0_1"), /not a valid release version/);
  assert.match(releaseVersionError("v1.4.0 ", "1.4.0"), /not a valid release version/);
  assert.match(
    releaseVersionError(`v1.4.0-${"a".repeat(130)}`, `1.4.0-${"a".repeat(130)}`),
    /not a valid release version/
  );
});

test("rejects a missing version on either side", () => {
  assert.ok(releaseVersionError("", "1.4.0"));
  assert.ok(releaseVersionError("v1.4.0", undefined));
});

test("CLI exits 1 on mismatch and 0 on match", () => {
  const dir = mkdtempSync(join(tmpdir(), "relver-"));
  const pkg = join(dir, "package.json");
  writeFileSync(pkg, JSON.stringify({ version: "1.3.0" }));
  const bad = spawnSync(process.execPath, [script, "v1.4.0", pkg], { encoding: "utf8" });
  assert.equal(bad.status, 1);
  assert.match(bad.stderr, /1\.3\.0/);
  const ok = spawnSync(process.execPath, [script, "v1.3.0", pkg], { encoding: "utf8" });
  assert.equal(ok.status, 0, ok.stderr);
});

test("check-version no longer gates ordinary PRs; the platform release checks the tag", async () => {
  const { readFileSync, existsSync } = await import("node:fs");
  const { parse } = await import("yaml");
  const wf = join(dirname(script), "..", "workflows");
  assert.equal(existsSync(join(wf, "check-version.yml")), false, "check-version.yml must not run on every PR");
  const { jobs } = parse(readFileSync(join(wf, "build-branch.yml"), "utf8"));
  // The check runs in the setup job, before anything is built or published.
  const step = jobs.branch_build_setup.steps.find((s) => /check-release-version\.mjs/.test(s.run ?? ""));
  assert.ok(step, "branch_build_setup must run check-release-version.mjs");
  assert.match(step.run, /BUILD_TYPE.*!=.*"Release"/, "the check must be skipped only for non-release builds");
  for (const [name, job] of Object.entries(jobs)) {
    if (name === "branch_build_setup") continue;
    assert.ok([job.needs].flat().includes("branch_build_setup"), `${name} must wait for the version check`);
  }
});

test("the release publishes the version it checked, without rewriting it", async () => {
  const { readFileSync } = await import("node:fs");
  const { parse } = await import("yaml");
  const wf = join(dirname(script), "..", "workflows");
  const { jobs } = parse(readFileSync(join(wf, "build-branch.yml"), "utf8"));
  const setup = jobs.branch_build_setup.steps.find((s) => s.id === "set_env_variables");
  assert.ok(setup, "branch_build_setup must have the set_env_variables step");
  // No sanitising of the release version: a value that is not a valid tag
  // fails instead of being published under a different name.
  assert.doesNotMatch(setup.run, /RELEASE_VERSION[^\n]*\|\s*sed/, "the release version must not be rewritten");
  assert.doesNotMatch(setup.run, /FLAT_RELEASE_VERSION/, "publish RELEASE_VERSION itself");
  assert.match(setup.run, /RELVERSION=["']?\$\{?RELEASE_VERSION\}?["']?\s*$/m, "publish the checked RELEASE_VERSION");
});
