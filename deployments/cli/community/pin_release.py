#!/usr/bin/env python3
# Copyright (c) Open Dash contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""Stamp the self-host scripts with the platform release they belong to.

  pin_release.py --tag vX.Y.Z --root REPO FILE...

Replaces, in each FILE, in place:

  @PI_DASH_RELEASE_TAG@          the release tag
  @PI_DASH_SHA256:<repo path>@   the SHA-256 of that file in REPO

build-branch.yml runs this on setup.sh and swarm.sh before it writes the
release manifest, so a published script installs exactly its own release and
runs only the release verifier it was published with. A FILE without the tag
placeholder, a tag that is not a platform tag, or a path outside REPO is an
error, and then no FILE is changed.
"""

import argparse
import hashlib
import pathlib
import re
import sys

TAG = re.compile(r"^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z-]+)?$")
TAG_PLACEHOLDER = "@PI_DASH_RELEASE_TAG@"
DIGEST_PLACEHOLDER = re.compile(r"@PI_DASH_SHA256:([^@\s]+)@")


def stamp(text, tag, root):
    if TAG_PLACEHOLDER not in text:
        raise ValueError(f"no {TAG_PLACEHOLDER} placeholder")

    def digest(match):
        rel = pathlib.PurePosixPath(match.group(1))
        if rel.is_absolute() or ".." in rel.parts:
            raise ValueError(f"not a path inside the repository: {match.group(1)}")
        path = root / rel
        if not path.is_file() or path.is_symlink():
            raise ValueError(f"not a regular file in the repository: {match.group(1)}")
        return hashlib.sha256(path.read_bytes()).hexdigest()

    text = DIGEST_PLACEHOLDER.sub(digest, text.replace(TAG_PLACEHOLDER, tag))
    if "@PI_DASH_" in text:
        raise ValueError("an unknown @PI_DASH_...@ placeholder is left")
    return text


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--tag", required=True)
    parser.add_argument("--root", required=True, help="repository checkout the digests are taken from")
    parser.add_argument("files", nargs="+")
    args = parser.parse_args(argv)

    if not TAG.match(args.tag):
        print(f"error: {args.tag!r} is not a platform release tag (vX.Y.Z)", file=sys.stderr)
        return 1
    root = pathlib.Path(args.root).resolve()
    stamped = {}
    for name in args.files:
        path = pathlib.Path(name)
        try:
            stamped[path] = stamp(path.read_text(), args.tag, root)
        except (OSError, ValueError) as err:
            print(f"error: {name}: {err}", file=sys.stderr)
            return 1
    for path, text in stamped.items():
        path.write_text(text)
        print(f"pinned {path.name} to {args.tag}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
