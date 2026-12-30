# Copyright (c) 2023-present AI Republic, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""Stage the bundled CLI for the desktop release (no wildcard executable selection).

One command is staged: `opendash` from an `opendash-v` release (rename
design rev 5: its archives `opendash-<target>` hold `opendash` only), or
`pidash` from a `pidash-v` release or an `opendash-v` release up to 0.1.40,
whose archives are `pidash-<target>`. The Open Dash Agent is owned by the CLI
release (`engine/<version>/` installed by `<cli> engine install`) and is
never part of the desktop bundle.

`--runner-tag` must name one runner release (`opendash-vX.Y.Z`, or
`pidash-vX.Y.Z`). The archives are taken from that release only after GitHub's
own records show our release workflow published them: the release and every
archive were uploaded by `github-actions[bot]`, and each downloaded archive's
SHA-256 equals the digest GitHub computed when it was uploaded. The staged
command comes from exactly the bytes that were checked. Any failure stages
nothing.

This replaced the cosign check of the release's signed manifest (2026-12-28):
it needs no tool beyond `gh`. It does not catch an archive uploaded with a
leaked workflow token; the installed CLI still checks the signed manifest when
it updates itself.
"""

import argparse
import hashlib
import importlib.util
import io
import json
from pathlib import Path, PurePosixPath
import subprocess
import tarfile
import tempfile
import zipfile


REPOSITORY = "The-AI-Republic/pi-dash"
VERIFIER = Path(__file__).resolve().parents[2] / "release/verify/release_manifest.py"


def release_manifest():
    """The repo's release verifier, loaded from its path (stdlib only)."""
    spec = importlib.util.spec_from_file_location("release_manifest", VERIFIER)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def targets(target):
    if target == "universal-apple-darwin":
        return ["aarch64-apple-darwin", "x86_64-apple-darwin"]
    if target in ("x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu"):
        return [target]
    raise ValueError(f"Unsupported bundle target: {target}")


COMMANDS = ("opendash", "pidash")


def assets(target, command="opendash"):
    """Exact release asset and member names, including Windows executable suffixes."""
    if command not in COMMANDS:
        raise ValueError(f"unknown command {command!r}")
    windows = target.endswith("windows-msvc")
    suffix = ".exe" if windows else ""
    archive_suffix = ".zip" if windows else ".tar.xz"
    return [
        (
            REPOSITORY,
            f"{command}-{target}{archive_suffix}",
            f"{command}{suffix}",
            f"{command}{suffix}",
        ),
    ]


def release_asset_names(tag):
    """The asset names of runner release TAG."""
    out = subprocess.check_output(
        ["gh", "release", "view", tag, "--repo", REPOSITORY, "--json", "assets", "-q", ".assets[].name"],
        text=True,
    )
    return {line.strip() for line in out.splitlines() if line.strip()}


def layout(tag, architectures, names):
    """(command, manifest names) of release TAG, from its asset NAMES.

    An `opendash-v` release from rev 5 on carries `opendash-<target>` archives
    and `opendash-release-manifest.json`; it is bundled as `opendash`. Any
    other runner release (a `pidash-v` one, or an `opendash-v` one up to
    0.1.40) carries `pidash-<target>` and `release-manifest.json`; it is
    bundled as `pidash`, as before.
    """
    verifier = release_manifest()
    manifest = verifier.manifest_names(tag)
    if manifest[0] in names and manifest[0] != verifier.MANIFEST_NAME:
        # A rev-5 opendash-v release: opendash, for every target, or nothing.
        missing = [
            assets(a, "opendash")[0][1]
            for a in architectures
            if assets(a, "opendash")[0][1] not in names
        ]
        if missing:
            raise ValueError(f"{tag} has no {', '.join(missing)} to bundle")
        return "opendash", manifest
    return "pidash", (verifier.MANIFEST_NAME, verifier.BUNDLE_NAME)


PUBLISHER = "github-actions[bot]"


def release_metadata(repo, tag):
    """GitHub's record of release TAG of REPO (author, assets, digests)."""
    return json.loads(
        subprocess.check_output(["gh", "api", f"repos/{repo}/releases/tags/{tag}"], text=True)
    )


def download(repo, tag, asset, pinned=None):
    """Download one third-party release asset (the Tauri CLI), checked against
    GitHub's digest and, when given, the digest pinned in the repo. Pi Dash's
    own releases go through `published_runner_archives` instead."""
    metadata = release_metadata(repo, tag)
    digest = next((a.get("digest") for a in metadata["assets"] if a["name"] == asset), None)
    if not digest or not digest.startswith("sha256:"):
        raise ValueError(f"Missing SHA-256 digest for {repo}@{tag}/{asset}")
    if pinned is not None and digest != pinned:
        raise ValueError(
            f"{repo}@{tag}/{asset} publishes {digest}, but the repo pins {pinned}"
        )
    with tempfile.TemporaryDirectory(prefix="pidash-agent-asset-") as directory:
        subprocess.run(
            [
                "gh",
                "release",
                "download",
                tag,
                "--repo",
                repo,
                "--pattern",
                asset,
                "--dir",
                directory,
            ],
            check=True,
        )
        payload = (Path(directory) / asset).read_bytes()
    if f"sha256:{hashlib.sha256(payload).hexdigest()}" != digest:
        raise ValueError(f"Checksum mismatch for {asset}")
    return payload


def published_runner_archives(tag, archives):
    """{archive: bytes} for ARCHIVES of runner release TAG, read once and
    checked against GitHub's record of that release: published by our release
    workflow (`github-actions[bot]`), and each archive's bytes matching the
    SHA-256 digest GitHub computed at upload. Raises ValueError, and returns
    nothing, unless every archive passes."""
    verifier = release_manifest()
    if not verifier.FAMILIES["runner"]["tag"].match(tag or ""):
        raise ValueError(f"{tag!r} is not a runner release tag (opendash-vX.Y.Z or pidash-vX.Y.Z)")
    if not archives:
        raise ValueError("no archives to verify")
    metadata = release_metadata(REPOSITORY, tag)
    problems = []
    if metadata.get("draft") or metadata.get("tag_name") != tag:
        problems.append(f"GitHub returned {metadata.get('tag_name')!r}, not the published release {tag}")
    author = (metadata.get("author") or {}).get("login")
    if author != PUBLISHER:
        problems.append(f"the release was created by {author!r}, not {PUBLISHER}")
    published = {a["name"]: a for a in metadata.get("assets", [])}
    digests = {}
    for name in archives:
        asset = published.get(name)
        if asset is None:
            problems.append(f"{name} is not in the release")
            continue
        uploader = (asset.get("uploader") or {}).get("login")
        if uploader != PUBLISHER:
            problems.append(f"{name} was uploaded by {uploader!r}, not {PUBLISHER}")
        digest = asset.get("digest") or ""
        if not digest.startswith("sha256:"):
            problems.append(f"{name} has no SHA-256 digest on GitHub")
        digests[name] = digest
    if problems:
        raise ValueError(f"{REPOSITORY}@{tag} does not verify: " + "; ".join(problems))
    with tempfile.TemporaryDirectory(prefix="pidash-runner-release-") as directory:
        command = ["gh", "release", "download", tag, "--repo", REPOSITORY, "--dir", directory]
        for name in archives:
            command += ["--pattern", name]
        try:
            subprocess.run(command, check=True)
        except subprocess.CalledProcessError as err:
            raise ValueError(
                f"could not download {', '.join(archives)} from {REPOSITORY}@{tag} "
                f"(gh exited {err.returncode})"
            ) from err
        payloads = {}
        for name in archives:
            # The bytes kept are the bytes checked.
            payload = (Path(directory) / name).read_bytes()
            if f"sha256:{hashlib.sha256(payload).hexdigest()}" != digests[name]:
                raise ValueError(
                    f"{REPOSITORY}@{tag} does not verify: {name} does not match "
                    f"the digest GitHub recorded ({digests[name]})"
                )
            payloads[name] = payload
    return payloads


def executable_bytes(payload, archive, member):
    # Read exactly one regular executable into memory. Never extract paths or
    # symlinks supplied by the archive onto the build host.
    if archive.endswith(".zip"):
        with zipfile.ZipFile(io.BytesIO(payload)) as source:
            matches = [
                item
                for item in source.infolist()
                if not item.is_dir() and PurePosixPath(item.filename).name == member
            ]
            if len(matches) != 1:
                raise ValueError(f"Expected exactly one {member} in {archive}")
            return source.read(matches[0])
    with tarfile.open(fileobj=io.BytesIO(payload), mode="r:*") as source:
        matches = [
            item
            for item in source.getmembers()
            if item.isfile() and PurePosixPath(item.name).name == member
        ]
        if len(matches) != 1:
            raise ValueError(f"Expected exactly one {member} in {archive}")
        with source.extractfile(matches[0]) as executable:
            return executable.read()


def stage(target, runner_tag, output):
    """Stage the release's command into OUTPUT; returns its name."""
    output = Path(output)
    verifier = release_manifest()
    if not verifier.FAMILIES["runner"]["tag"].match(runner_tag or ""):
        raise ValueError(f"{runner_tag!r} is not a runner release tag (opendash-vX.Y.Z or pidash-vX.Y.Z)")
    architectures = targets(target)
    command, _ = layout(runner_tag, architectures, release_asset_names(runner_tag))
    wanted = [
        (architecture, archive, member, destination)
        for architecture in architectures
        for _, archive, member, destination in assets(architecture, command)
    ]
    # Verify every archive (both macOS slices) before anything is written.
    payloads = published_runner_archives(runner_tag, [archive for _, archive, _, _ in wanted])
    executables = [
        (architecture, destination, executable_bytes(payloads[archive], archive, member))
        for architecture, archive, member, destination in wanted
    ]
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="pidash-agent-slices-") as directory:
        slices = {}
        for architecture, destination, payload in executables:
            path = Path(directory) / architecture / destination
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(payload)
            path.chmod(0o755)
            slices.setdefault(destination, []).append(path)
        for name, paths in slices.items():
            destination = output / name
            if len(paths) == 2:
                subprocess.run(
                    ["lipo", "-create", *map(str, paths), "-output", str(destination)], check=True
                )
                subprocess.run(
                    ["lipo", str(destination), "-verify_arch", "arm64", "x86_64"], check=True
                )
            else:
                destination.write_bytes(paths[0].read_bytes())
            destination.chmod(0o755)
    return command


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", required=True)
    parser.add_argument(
        "--runner-tag", required=True, help="the runner release to bundle, opendash-vX.Y.Z (or pidash-vX.Y.Z)"
    )
    parser.add_argument("--output", type=Path, default=Path("bin"))
    args = parser.parse_args()
    command = stage(args.target, args.runner_tag, args.output)
    print(f"staged {command} from {args.runner_tag}")


if __name__ == "__main__":
    main()
