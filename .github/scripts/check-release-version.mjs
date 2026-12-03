// Platform release version check. A platform release is a manual "Release"
// run of build-branch.yml with a `v<semver>` version; its publisher creates
// the tag, and no workflow starts on a tag push. The version must match the
// root package.json of the staged commit, which RELEASING.md bumps in the
// release commit. Ordinary PRs to main do not bump the version, so this runs
// at release time only. The release publishes the version unchanged as the
// git tag, the Docker image tag and the GitHub Release name, so it must be a
// valid value for all three: `v<major>.<minor>.<patch>` with an optional
// `-<prerelease>` of letters, digits, `.` and `-` (no `+` build metadata,
// which Docker tags cannot carry), at most 128 characters. Dependency-free.
// Usage: node .github/scripts/check-release-version.mjs <tag-or-version> [package.json]
import { readFileSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

/** The release versions build-branch.yml accepts and publishes unchanged. */
export const RELEASE_VERSION_PATTERN =
  /^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z]+([.-][0-9A-Za-z]+)*)?$/;
const MAX_DOCKER_TAG_LENGTH = 128;

/** Return null when `tag` is a publishable release version naming `pkgVersion`, else an error message. */
export function releaseVersionError(tag, pkgVersion) {
  if (!tag) return "no release tag or version given";
  if (!pkgVersion) return "package.json has no version";
  if (!RELEASE_VERSION_PATTERN.test(tag) || tag.length > MAX_DOCKER_TAG_LENGTH) {
    return `${JSON.stringify(tag)} is not a valid release version; use v<major>.<minor>.<patch>[-<prerelease>] with only letters, digits, "." and "-" in the prerelease, at most ${MAX_DOCKER_TAG_LENGTH} characters (it is published unchanged as the git and Docker tag)`;
  }
  const version = tag.slice(1);
  if (version === pkgVersion) return null;
  return `release ${tag} is version ${version}, but package.json says ${pkgVersion}; bump package.json in the release commit (see RELEASING.md)`;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const [tag, pkgPath = join(dirname(fileURLToPath(import.meta.url)), "..", "..", "package.json")] =
    process.argv.slice(2);
  const { version } = JSON.parse(readFileSync(pkgPath, "utf8"));
  const error = releaseVersionError(tag, version);
  if (error) {
    console.error(`::error::${error}`);
    process.exit(1);
  }
  console.log(`OK: release ${tag} matches package.json version ${version}`);
}
