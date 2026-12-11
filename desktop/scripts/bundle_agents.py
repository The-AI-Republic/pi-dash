# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""Stage the bundled CLI for the desktop release (no wildcard executable selection).

Only `pidash` is staged. The Pi Dash Agent is owned by the CLI release
(`engine/<version>/` installed by `pidash engine install`) and is never part
of the desktop bundle.

`--runner-tag` must name one runner release (`pidash-vX.Y.Z`). The archives
are taken from that release only after its signed manifest verifies
(release/verify/release_manifest.py, cosign pinned to release.yml on main),
and the staged `pidash` comes from exactly the bytes that were checked. Any
failure stages nothing.

The staged directory also gains `pidash.version`: the bundled CLI's bare
semver (the tag without its `pidash-v` prefix), so the app can compare the
installed CLI against the bundled one at runtime without running a binary.
"""

import argparse
import hashlib
import importlib.util
import io
import json
import os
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


def assets(target):
    """Exact release asset and member names, including Windows executable suffixes."""
    windows = target.endswith("windows-msvc")
    suffix = ".exe" if windows else ""
    archive_suffix = ".zip" if windows else ".tar.xz"
    return [
        (
            REPOSITORY,
            f"pidash-{target}{archive_suffix}",
            f"pidash{suffix}",
            f"pidash{suffix}",
        ),
    ]


def download(repo, tag, asset, pinned=None):
    """Download one third-party release asset (the Tauri CLI), checked against
    GitHub's digest and, when given, the digest pinned in the repo. Pi Dash's
    own releases go through `verified_runner_archives` instead."""
    metadata = json.loads(
        subprocess.check_output(["gh", "api", f"repos/{repo}/releases/tags/{tag}"], text=True)
    )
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


def verified_runner_archives(tag, archives, cosign="cosign"):
    """{archive: bytes} for ARCHIVES of runner release TAG, read once and
    checked against that release's signed manifest. Raises ValueError, and
    returns nothing, unless every archive verifies."""
    verifier = release_manifest()
    if not verifier.FAMILIES["runner"]["tag"].match(tag or ""):
        raise ValueError(f"{tag!r} is not a runner release tag (pidash-vX.Y.Z)")
    if not archives:
        raise ValueError("no archives to verify")
    with tempfile.TemporaryDirectory(prefix="pidash-runner-release-") as directory:
        names = (verifier.MANIFEST_NAME, verifier.BUNDLE_NAME, *archives)
        command = ["gh", "release", "download", tag, "--repo", REPOSITORY, "--dir", directory]
        for name in names:
            command += ["--pattern", name]
        try:
            subprocess.run(command, check=True)
        except subprocess.CalledProcessError as err:
            # gh fails the whole call when any pattern matches no asset: an
            # unsigned release (no bundle) or one missing an archive.
            raise ValueError(
                f"could not download {', '.join(names)} from {REPOSITORY}@{tag} "
                f"(gh exited {err.returncode}; a release without its signed "
                "manifest or one of these archives cannot be bundled)"
            ) from err
        problems, _, manifest = verifier.verify(
            directory,
            family="runner",
            tag=tag,
            repository=REPOSITORY,
            cosign=cosign,
            only=list(archives),
        )
        if problems:
            raise ValueError(f"{REPOSITORY}@{tag} does not verify: " + "; ".join(problems))
        payloads = {}
        for name in archives:
            # Re-check the bytes actually kept, so nothing can change between
            # the verifier reading the file and this read.
            payload = (Path(directory) / name).read_bytes()
            if hashlib.sha256(payload).hexdigest() != manifest["assets"][name]["sha256"]:
                raise ValueError(f"{name} changed after it was verified")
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


def runner_version(runner_tag):
    """The bare semver a runner release tag names (`pidash-v0.1.30` -> `0.1.30`).

    The tag shape is enforced by the signed-manifest verifier before anything
    is staged; this only strips the prefix for the version record.
    """
    prefix = "pidash-v"
    if not runner_tag.startswith(prefix) or runner_tag == prefix:
        raise ValueError(f"{runner_tag!r} is not a runner release tag (pidash-vX.Y.Z)")
    return runner_tag[len(prefix):]


def stage(target, runner_tag, output, cosign="cosign"):
    output = Path(output)
    wanted = [
        (architecture, archive, member, destination)
        for architecture in targets(target)
        for _, archive, member, destination in assets(architecture)
    ]
    # Verify every archive (both macOS slices) before anything is written.
    payloads = verified_runner_archives(
        runner_tag, [archive for _, archive, _, _ in wanted], cosign=cosign
    )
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
    # Last: the version record, so a failed stage never leaves a version file
    # pointing at binaries that did not verify.
    (output / "pidash.version").write_text(runner_version(runner_tag) + "\n")
    print(f"[bundle-agents] bundled {runner_tag} for {target} -> {output}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", required=True)
    parser.add_argument(
        "--runner-tag", required=True, help="the runner release to bundle, pidash-vX.Y.Z"
    )
    parser.add_argument("--output", type=Path, default=Path("bin"))
    parser.add_argument("--cosign", default=os.environ.get("COSIGN", "cosign"))
    args = parser.parse_args()
    stage(args.target, args.runner_tag, args.output, cosign=args.cosign)


if __name__ == "__main__":
    main()
