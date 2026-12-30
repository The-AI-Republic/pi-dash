#!/usr/bin/env python3
# Copyright (c) 2023-present AI Republic, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""Build and verify the signed release manifest of a Pi Dash release.

Pi Dash publishes two release families, each from its own workflow:

  runner    tag opendash-vX.Y.Z   .github/workflows/release.yml
            (and the legacy pidash-vX.Y.Z, published from the same build)
  platform  tag vX.Y.Z            .github/workflows/build-branch.yml

Every release carries `release-manifest.json` (each asset's SHA-256 and size;
for the platform, also each image's digest; each tag of a runner release
has its own, naming that tag) and
`release-manifest.json.sigstore.json`, a Sigstore bundle made by that
family's workflow on main with GitHub's OIDC identity (keyless cosign).

  build  --family F --tag T --commit SHA --repository OWNER/REPO DIR
         [--images-dir D --image-repository R]
      write DIR/release-manifest.json (used by the release workflows)

  verify --family F [--tag T] [--repository OWNER/REPO] [--asset NAME]...
         [--print-images] [--cosign PATH] DIR
      check the bundle with `cosign verify-blob`, pinned to the family's
      workflow identity, then check the manifest names that family (and tag)
      and that every asset in DIR is present with the signed digest

Standard library only, so it runs with `python3 -I` anywhere, including the
verifier container (see README.md next to this file). Exit 0 when everything
checks out, 1 when something does not, 2 on a usage error.
"""

import argparse
import hashlib
import json
import os
import pathlib
import re
import shutil
import stat
import subprocess
import sys
import tempfile

SCHEMA = 1
MANIFEST_NAME = "release-manifest.json"
BUNDLE_NAME = MANIFEST_NAME + ".sigstore.json"
# opendash-v runner releases (rename design §5 "P2, rev 5") name their
# manifest differently: runners 0.1.39-0.1.40 ask opendash-v for
# release-manifest.json first and fall back to pidash-v only on a 404, so the
# opendash line must not answer that name.
OPENDASH_MANIFEST_NAME = "opendash-release-manifest.json"
OPENDASH_BUNDLE_NAME = OPENDASH_MANIFEST_NAME + ".sigstore.json"
DEFAULT_REPOSITORY = "The-AI-Republic/pi-dash"
OIDC_ISSUER = "https://token.actions.githubusercontent.com"
# The publisher environment only deploys from main, so a genuine release is
# always signed by the family's workflow at refs/heads/main.
SIGNING_REF = "refs/heads/main"

FAMILIES = {
    "runner": {
        "workflow": "release.yml",
        "tag": re.compile(r"^(opendash|pidash)-v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$"),
        "images": False,
    },
    "platform": {
        "workflow": "build-branch.yml",
        "tag": re.compile(r"^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z-]+)?$"),
        "images": True,
    },
}

COMMIT = re.compile(r"^[0-9a-f]{40}$")
SHA256 = re.compile(r"^[0-9a-f]{64}$")
IMAGE_DIGEST = re.compile(r"^sha256:[0-9a-f]{64}$")
REPOSITORY = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$")
# A plain file name: no directory part, no leading dot, nothing a shell or a
# path join could turn into somewhere else.
SAFE_NAME = re.compile(r"^[A-Za-z0-9_+@-][A-Za-z0-9_.+@-]*$")
SKIPPED = {MANIFEST_NAME, BUNDLE_NAME, OPENDASH_MANIFEST_NAME, OPENDASH_BUNDLE_NAME}


def manifest_names(tag):
    """(manifest, bundle) file names of the release ``tag``."""
    if (tag or "").startswith("opendash-v"):
        return OPENDASH_MANIFEST_NAME, OPENDASH_BUNDLE_NAME
    return MANIFEST_NAME, BUNDLE_NAME


def _default_names(directory, tag):
    """The manifest a downloaded release DIR holds. An opendash-v release
    from rev 5 on has the opendash name; releases up to 0.1.40 have
    release-manifest.json under both tags, so that name still counts. With no
    tag, whichever is there (release-manifest.json if both)."""
    has_opendash = (directory / OPENDASH_MANIFEST_NAME).is_file()
    if tag:
        if manifest_names(tag)[0] == OPENDASH_MANIFEST_NAME and has_opendash:
            return OPENDASH_MANIFEST_NAME, OPENDASH_BUNDLE_NAME
        return MANIFEST_NAME, BUNDLE_NAME
    if has_opendash and not (directory / MANIFEST_NAME).is_file():
        return OPENDASH_MANIFEST_NAME, OPENDASH_BUNDLE_NAME
    return MANIFEST_NAME, BUNDLE_NAME


class Problem(Exception):
    pass


def signer_identity(family, repository):
    return f"https://github.com/{repository}/.github/workflows/{FAMILIES[family]['workflow']}@{SIGNING_REF}"


def _sha256(path):
    """Digest and size of a regular file, refusing to follow a symlink."""
    fd = os.open(path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
    with os.fdopen(fd, "rb") as fh:
        if not stat.S_ISREG(os.fstat(fh.fileno()).st_mode):
            raise Problem(f"not a regular file: {path.name}")
        h, size = hashlib.sha256(), 0
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
            size += len(chunk)
    return h.hexdigest(), size


# --------------------------------------------------------------------------
# Build
# --------------------------------------------------------------------------


def _image_digests(images_dir):
    images = {}
    for path in sorted(pathlib.Path(images_dir).glob("*.digest")):
        name = path.name[: -len(".digest")]
        digest = path.read_text().strip()
        if not SAFE_NAME.match(name):
            raise ValueError(f"unsafe image name: {name!r}")
        if not IMAGE_DIGEST.match(digest):
            raise ValueError(f"{path.name} does not hold a sha256 image digest")
        images[name] = digest
    return images


def build_manifest(directory, *, family, tag, commit, repository, images_dir=None, image_repository=None):
    """The manifest of the flat release directory DIR, as a dict."""
    if family not in FAMILIES:
        raise ValueError(f"unknown family {family!r}; expected one of {', '.join(FAMILIES)}")
    rules = FAMILIES[family]
    if not rules["tag"].match(tag or ""):
        raise ValueError(f"tag {tag!r} is not a {family} release tag")
    if not COMMIT.match(commit or ""):
        raise ValueError("commit must be a full 40-character SHA")
    if not REPOSITORY.match(repository or ""):
        raise ValueError(f"repository {repository!r} is not OWNER/REPO")

    directory = pathlib.Path(directory)
    assets = {}
    for entry in sorted(directory.iterdir(), key=lambda p: p.name):
        if entry.name in SKIPPED:
            continue
        mode = entry.lstat().st_mode
        if not stat.S_ISREG(mode):
            raise ValueError(f"release assets are plain files; refusing {entry.name}")
        if not SAFE_NAME.match(entry.name):
            raise ValueError(f"unsafe asset name: {entry.name!r}")
        digest, size = _sha256(entry)
        assets[entry.name] = {"sha256": digest, "size": size}

    manifest = {
        "schema": SCHEMA,
        "family": family,
        "repository": repository,
        "tag": tag,
        "commit": commit,
        "assets": assets,
    }
    if rules["images"]:
        images = _image_digests(images_dir) if images_dir else {}
        if not images:
            raise ValueError(f"a {family} release must record its image digests")
        if not image_repository:
            raise ValueError(f"a {family} release must name its image repository")
        manifest["image_repository"] = image_repository
        manifest["images"] = images
    elif images_dir:
        raise ValueError(f"a {family} release has no images")
    return manifest


def write_manifest(manifest, path):
    pathlib.Path(path).write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n")


# --------------------------------------------------------------------------
# Verify
# --------------------------------------------------------------------------


def verify_signature(cosign, blob, bundle, identity):
    """Run cosign; raise Problem unless the bundle verifies for IDENTITY."""
    exe = shutil.which(cosign) if os.sep not in cosign else (cosign if os.access(cosign, os.X_OK) else None)
    if not exe:
        raise Problem(f"cosign not found ({cosign}); install it or use the verifier container")
    cmd = [
        exe,
        "verify-blob",
        "--bundle",
        str(bundle),
        "--certificate-identity",
        identity,
        "--certificate-oidc-issuer",
        OIDC_ISSUER,
        str(blob),
    ]
    result = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    if result.returncode != 0:
        detail = (result.stdout or "").strip().splitlines()
        tail = f" ({detail[-1]})" if detail else ""
        raise Problem(f"signature does not verify for {identity}{tail}")


def check_manifest(manifest, *, family, tag, repository):
    """Problems with the manifest's own fields (after the signature passed)."""
    problems = []
    if not isinstance(manifest, dict) or manifest.get("schema") != SCHEMA:
        return [f"unsupported manifest schema (expected {SCHEMA})"]
    if manifest.get("family") != family:
        problems.append(f"wrong family: the manifest is for {manifest.get('family')!r}, expected {family!r}")
    if manifest.get("repository") != repository:
        problems.append(f"wrong repository: the manifest is for {manifest.get('repository')!r}, expected {repository!r}")
    got_tag = manifest.get("tag")
    if not FAMILIES[family]["tag"].match(str(got_tag)):
        problems.append(f"tag {got_tag!r} is not a {family} release tag")
    if tag is not None and got_tag != tag:
        problems.append(f"wrong tag: the manifest is for {got_tag!r}, expected {tag!r}")
    assets = manifest.get("assets")
    if not isinstance(assets, dict) or not assets:
        problems.append("the manifest lists no assets")
    else:
        for name, entry in assets.items():
            if not isinstance(name, str) or not SAFE_NAME.match(name) or name in SKIPPED:
                problems.append(f"unsafe asset name in the manifest: {name!r}")
            elif not isinstance(entry, dict) or not SHA256.match(str(entry.get("sha256"))):
                problems.append(f"no valid sha256 for {name}")
    images = manifest.get("images")
    if FAMILIES[family]["images"]:
        if not isinstance(images, dict) or not images:
            problems.append(f"a {family} manifest must list its images")
        else:
            for name, digest in images.items():
                if not SAFE_NAME.match(str(name)) or not IMAGE_DIGEST.match(str(digest)):
                    problems.append(f"bad image entry: {name!r}")
            if not isinstance(manifest.get("image_repository"), str) or not manifest["image_repository"]:
                problems.append(f"a {family} manifest must name its image repository")
    elif images:
        problems.append(f"a {family} manifest lists images")
    return problems


def check_assets(directory, assets, only=None):
    """Problems with the assets in DIR against the signed list."""
    directory = pathlib.Path(directory)
    problems, ok = [], []
    names = sorted(assets)
    if only:
        names = []
        for name in only:
            if name not in assets:
                problems.append(f"not in the signed manifest: {name}")
            else:
                names.append(name)
    for name in names:
        path = directory / name
        if not os.path.lexists(path):
            problems.append(f"missing asset: {name}")
            continue
        try:
            digest, size = _sha256(path)
        except (Problem, OSError):
            problems.append(f"not a regular file: {name}")
            continue
        if digest != assets[name]["sha256"] or ("size" in assets[name] and size != assets[name]["size"]):
            problems.append(f"digest mismatch: {name}")
        else:
            ok.append(name)
    return problems, ok


def verify(directory, *, family, tag=None, repository=DEFAULT_REPOSITORY, cosign="cosign", only=None,
           manifest_path=None, bundle_path=None):
    """(problems, verified asset names, manifest or None)."""
    if family not in FAMILIES:
        return [f"unknown family {family!r}; expected one of {', '.join(FAMILIES)}"], [], None
    directory = pathlib.Path(directory)
    default_manifest, default_bundle = _default_names(directory, tag)
    manifest_path = pathlib.Path(manifest_path) if manifest_path else directory / default_manifest
    bundle_path = pathlib.Path(bundle_path) if bundle_path else directory / default_bundle
    for p in (manifest_path, bundle_path):
        if not p.is_file():
            return [f"missing {p.name}; download it from the same release"], [], None

    # Read the bytes once and verify those exact bytes, so the file cannot
    # change between the signature check and the parse.
    blob = manifest_path.read_bytes()
    fd, tmp = tempfile.mkstemp(prefix="release-manifest.")
    pinned = pathlib.Path(tmp)
    try:
        with os.fdopen(fd, "wb") as fh:
            fh.write(blob)
        verify_signature(cosign, pinned, bundle_path, signer_identity(family, repository))
    except Problem as err:
        return [str(err)], [], None
    finally:
        pinned.unlink(missing_ok=True)

    try:
        manifest = json.loads(blob)
    except ValueError:
        return ["the signed manifest is not valid JSON"], [], None
    problems = check_manifest(manifest, family=family, tag=tag, repository=repository)
    if problems:
        return problems, [], manifest
    problems, ok = check_assets(directory, manifest["assets"], only)
    return problems, ok, manifest


# --------------------------------------------------------------------------
# CLI
# --------------------------------------------------------------------------


def main(argv=None):
    parser = argparse.ArgumentParser(prog="release_manifest.py", description=__doc__.split("\n\n")[0])
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_build = sub.add_parser("build", help="write DIR/release-manifest.json (opendash-release-manifest.json for opendash-v)")
    p_build.add_argument("directory")
    p_build.add_argument("--family", required=True, choices=sorted(FAMILIES))
    p_build.add_argument("--tag", required=True)
    p_build.add_argument("--commit", required=True)
    p_build.add_argument("--repository", required=True)
    p_build.add_argument("--images-dir", help="directory of <image>.digest files (platform)")
    p_build.add_argument("--image-repository", help="registry namespace the images are pushed to (platform)")

    p_verify = sub.add_parser("verify", help="verify a downloaded release")
    p_verify.add_argument("directory")
    p_verify.add_argument("--family", required=True)
    p_verify.add_argument("--tag", help="the release tag you meant to download (recommended)")
    p_verify.add_argument("--repository", default=DEFAULT_REPOSITORY)
    p_verify.add_argument("--asset", action="append", dest="only", help="verify only this asset (repeatable)")
    p_verify.add_argument("--manifest", help=f"path of {MANIFEST_NAME} if not in DIR")
    p_verify.add_argument("--bundle", help=f"path of {BUNDLE_NAME} if not in DIR")
    p_verify.add_argument("--cosign", default=os.environ.get("COSIGN", "cosign"))
    p_verify.add_argument("--print-images", action="store_true", help="print each image pinned by digest")
    args = parser.parse_args(argv)

    if args.cmd == "build":
        try:
            manifest = build_manifest(
                args.directory,
                family=args.family,
                tag=args.tag,
                commit=args.commit,
                repository=args.repository,
                images_dir=args.images_dir,
                image_repository=args.image_repository,
            )
        except (ValueError, Problem) as err:
            print(f"error: {err}", file=sys.stderr)
            return 1
        name, _ = manifest_names(args.tag) if args.family == "runner" else (MANIFEST_NAME, BUNDLE_NAME)
        write_manifest(manifest, pathlib.Path(args.directory) / name)
        print(f"wrote {name}: {args.family} {args.tag}, {len(manifest['assets'])} assets")
        return 0

    problems, ok, manifest = verify(
        args.directory,
        family=args.family,
        tag=args.tag,
        repository=args.repository,
        cosign=args.cosign,
        only=args.only,
        manifest_path=args.manifest,
        bundle_path=args.bundle,
    )
    for p in problems:
        print(f"FAIL {p}", file=sys.stderr)
    if problems:
        print("release does NOT verify; do not install it", file=sys.stderr)
        return 1
    print(f"signature OK: {args.family} {manifest['tag']} signed by {signer_identity(args.family, args.repository)}")
    print(f"commit {manifest['commit']}")
    for name in ok:
        print(f"OK {name}")
    if args.print_images and manifest.get("images"):
        for name, digest in sorted(manifest["images"].items()):
            print(f"{manifest['image_repository']}/{name}@{digest}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
