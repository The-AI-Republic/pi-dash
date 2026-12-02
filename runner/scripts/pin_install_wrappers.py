#!/usr/bin/env python3
"""Stamp the runner install wrappers with their release.

The release workflow runs this on the finished candidate, before the signed
release manifest is written:

    python3 -I runner/scripts/pin_install_wrappers.py --tag pidash-v0.1.40 \\
        --assets candidate/files runner/install.sh runner/install.ps1

Each wrapper in the source tree carries placeholders:

- ``@PIDASH_RELEASE_TAG@``: replaced with the release tag. Every wrapper
  must carry it; a wrapper without it would not be pinned to a release.
- ``@PIDASH_SHA256:<asset>@``: replaced with the SHA-256 of ``<asset>`` in
  the assets directory. The wrapper refuses any download whose digest
  differs, so it installs only this release's bytes.

The stamped copies are written into the assets directory under the
wrappers' own names. The step fails, writing nothing, when an asset is
missing or not a regular file, a placeholder is unknown or left over, the
tag is not a runner tag, or a wrapper mentions ``releases/latest``.
"""

import argparse
import hashlib
import re
import stat
import sys
from pathlib import Path

TAG_PLACEHOLDER = "@PIDASH_RELEASE_TAG@"
DIGEST_PLACEHOLDER = re.compile(r"@PIDASH_SHA256:([A-Za-z0-9._-]+)@")
ANY_PLACEHOLDER = re.compile(r"@PIDASH_[A-Za-z0-9_:.-]*@")
RUNNER_TAG = re.compile(r"^pidash-v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$")


class PinError(Exception):
    pass


def sha256_of(path):
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode):
        raise PinError(f"{path.name} is not a regular file in the assets directory")
    digest = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def stamp(text, tag, digests):
    """Replace the placeholders in ``text``; ``digests`` maps asset name to
    SHA-256 for every asset ``text`` names."""
    text = text.replace(TAG_PLACEHOLDER, tag)
    return DIGEST_PLACEHOLDER.sub(lambda m: digests[m.group(1)], text)


def pin(wrapper, tag, assets):
    # Bytes, not read_text(): keep the wrapper's line endings as they are.
    text = wrapper.read_bytes().decode("utf-8")
    name = wrapper.name
    if TAG_PLACEHOLDER not in text:
        raise PinError(f"{name} carries no {TAG_PLACEHOLDER}; it would not be pinned to {tag}")
    if "releases/latest" in text:
        raise PinError(f"{name} mentions releases/latest; it must name its release")
    digests = {}
    for asset in sorted(set(DIGEST_PLACEHOLDER.findall(text))):
        path = assets / asset
        if not path.exists() and not path.is_symlink():
            raise PinError(f"{name} pins {asset}, which is not among the release assets")
        digests[asset] = sha256_of(path)
    out = stamp(text, tag, digests)
    left = sorted(set(ANY_PLACEHOLDER.findall(out)))
    if left:
        raise PinError(f"{name} has unknown placeholders: {', '.join(left)}")
    return out


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--tag", required=True)
    parser.add_argument("--assets", required=True, type=Path)
    parser.add_argument("wrappers", nargs="+", type=Path)
    args = parser.parse_args(argv)
    try:
        if not RUNNER_TAG.match(args.tag):
            raise PinError(f"{args.tag!r} is not a runner release tag (pidash-v<version>)")
        # Stamp everything first, so a failure writes nothing.
        stamped = [(w.name, pin(w, args.tag, args.assets)) for w in args.wrappers]
    except (PinError, OSError) as err:
        print(f"pin_install_wrappers: {err}", file=sys.stderr)
        return 1
    for name, text in stamped:
        out = args.assets / name
        with out.open("w", encoding="utf-8", newline="") as f:
            f.write(text)
        if name.endswith(".sh"):
            out.chmod(0o755)
        print(f"pinned {name} to {args.tag}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
