// Copyright (c) Pi Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Self-test for the runner release pin check: the site's pinned runner
// release must be published, carry the verifying wrappers stamped with
// its own tag plus the signed manifest, and be the newest signed runner
// release, or the check fails and names what to bump.
import { describe, expect, it } from "vitest";

import { REQUIRED_ASSETS, evaluateRelease, findStampProblems, readPinnedTag } from "./check-runner-release.mjs";

const TAG = "pidash-v0.1.38";

function release(tag, { assets = REQUIRED_ASSETS, draft = false, prerelease = false } = {}) {
  return { tag_name: tag, draft, prerelease, assets: assets.map((name) => ({ name })) };
}

describe("readPinnedTag", () => {
  it("reads the tag from the pin module", () => {
    expect(readPinnedTag(`export const RUNNER_RELEASE_TAG = "${TAG}";\n`)).toBe(TAG);
  });

  it("refuses a module without an exact runner tag", () => {
    expect(() => readPinnedTag(`export const RUNNER_RELEASE_TAG = "latest";`)).toThrow(/RUNNER_RELEASE_TAG/);
  });
});

describe("evaluateRelease", () => {
  it("passes a published release with every asset when it is the newest signed one", () => {
    const pinned = release(TAG);
    expect(evaluateRelease({ tag: TAG, release: pinned, releases: [pinned, release("pidash-v0.1.37")] })).toEqual([]);
  });

  it("fails when the pinned release is not published", () => {
    const problems = evaluateRelease({ tag: TAG, release: null, releases: [release("pidash-v0.1.37")] });
    expect(problems).toHaveLength(1);
    expect(problems[0]).toMatch(/not published/);
  });

  it("fails a draft or a prerelease", () => {
    expect(evaluateRelease({ tag: TAG, release: release(TAG, { draft: true }), releases: [] }).join()).toMatch(/draft/);
    expect(evaluateRelease({ tag: TAG, release: release(TAG, { prerelease: true }), releases: [] }).join()).toMatch(
      /prerelease/
    );
  });

  it("names each missing asset", () => {
    const pinned = release(TAG, { assets: REQUIRED_ASSETS.filter((name) => !name.startsWith("install.")) });
    const problems = evaluateRelease({ tag: TAG, release: pinned, releases: [pinned] });
    expect(problems).toHaveLength(2);
    expect(problems.join("\n")).toContain("install.sh");
    expect(problems.join("\n")).toContain("install.ps1");
  });

  it("fails a stale pin once a newer signed runner release is out", () => {
    const pinned = release(TAG);
    const problems = evaluateRelease({ tag: TAG, release: pinned, releases: [release("pidash-v0.1.40"), pinned] });
    expect(problems).toHaveLength(1);
    expect(problems[0]).toMatch(/pidash-v0\.1\.40/);
    expect(problems[0]).toMatch(/RUNNER_RELEASE_TAG/);
  });

  it("ignores newer releases that are unsigned, drafts, prereleases or another family", () => {
    const pinned = release(TAG);
    const releases = [
      release("pidash-v0.1.41", { assets: ["install.sh"] }),
      release("pidash-v0.1.42", { draft: true }),
      release("pidash-v0.1.43-rc.1", { prerelease: true }),
      release("v9.0.0"),
      pinned,
    ];
    expect(evaluateRelease({ tag: TAG, release: pinned, releases })).toEqual([]);
  });

  it("compares versions numerically, not as strings", () => {
    const pinned = release("pidash-v0.1.10");
    expect(
      evaluateRelease({ tag: "pidash-v0.1.10", release: pinned, releases: [release("pidash-v0.1.9"), pinned] })
    ).toEqual([]);
  });
});

describe("findStampProblems", () => {
  it("accepts wrappers stamped with the pinned tag", () => {
    expect(findStampProblems("install.sh", `RELEASE_TAG='${TAG}'\n`, TAG)).toEqual([]);
    expect(findStampProblems("install.ps1", `    $releaseTag = '${TAG}'\n`, TAG)).toEqual([]);
  });

  it("refuses an unstamped source-tree wrapper", () => {
    const text = "RELEASE_TAG='@PIDASH_RELEASE_TAG@'\nX='@PIDASH_SHA256:pidash-installer.sh@'\n";
    expect(findStampProblems("install.sh", text, TAG).join()).toMatch(/placeholder/);
  });

  it("refuses a wrapper stamped with another tag", () => {
    expect(findStampProblems("install.sh", "RELEASE_TAG='pidash-v0.1.37'\n", TAG).join()).toMatch(/pidash-v0\.1\.38/);
  });
});
