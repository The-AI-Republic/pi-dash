#!/usr/bin/env python3
"""Stamp the runner install wrappers with their release.

The release workflow runs this on the finished candidate, before the signed
release manifests are written, once per tag the release is published under
(``opendash-v<version>`` and the legacy ``pidash-v<version>``):

    python3 -I runner/scripts/pin_install_wrappers.py --tag opendash-v0.1.40 \\
        --assets candidate/files --out candidate/tags/opendash-v0.1.40 \\
        runner/install.sh runner/install.ps1

Each tag is one release line (rename design §5 "P2, rev 5"): ``pidash-v*``
ships the ``pidash`` archives (both commands) and ``pidash-installer.*``,
``opendash-v*`` the ``opendash`` archives and ``opendash-installer.*``. The
line is the tag's prefix, and ``--assets`` is that tag's asset directory.

Each wrapper in the source tree carries placeholders:

- ``@PIDASH_RELEASE_TAG@``: replaced with the release tag. Every wrapper
  must carry it; a wrapper without it would not be pinned to a release.
- ``@PIDASH_LINE@``: replaced with the line (``pidash`` or ``opendash``).
- In the asset names below, a leading ``LINE-`` stands for the line's
  prefix, so one wrapper source serves both lines
  (``LINE-x86_64-unknown-linux-gnu.tar.xz``).
- ``@PIDASH_SHA256:<asset>@``: replaced with the SHA-256 of ``<asset>`` in
  the assets directory. The wrapper refuses any download whose digest
  differs, so it installs only this release's bytes.
- ``@PIDASH_GLIBC_MIN:<asset>@``: replaced with ``<major> <minor>``, the
  glibc floor the line's cargo-dist installer (``<line>-installer.sh`` in
  the assets directory) applies to the gnu archive ``<asset>``. The wrapper
  chooses between the gnu and musl archives with the same floor, so it
  hands cargo-dist's installer the archive that installer would pick.

The stamped copies are written under the wrappers' own names into ``--out``
(default: the assets directory). The step fails, writing nothing, when an asset is
missing or not a regular file, a placeholder is unknown or left over, the
tag is not a runner tag, a wrapper mentions ``releases/latest``, or the
installer carries no glibc floor for a gnu archive the wrapper names.
"""

import argparse
import hashlib
import re
import stat
import sys
from pathlib import Path

TAG_PLACEHOLDER = "@PIDASH_RELEASE_TAG@"
LINE_PLACEHOLDER = "@PIDASH_LINE@"
DIGEST_PLACEHOLDER = re.compile(r"@PIDASH_SHA256:([A-Za-z0-9._-]+)@")
ANY_PLACEHOLDER = re.compile(r"@PIDASH_[A-Za-z0-9_:.-]*@")
GLIBC_PLACEHOLDER = re.compile(r"@PIDASH_GLIBC_MIN:([A-Za-z0-9._-]+)@")
# Every runner release is published under both tags (docs/wiki/15-releasing.md).
RUNNER_TAG = re.compile(r"^(opendash|pidash)-v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$")


def line_of(tag):
    """The release line of a runner tag: its prefix."""
    return tag.split("-v", 1)[0]


def asset_name(name, line):
    """An asset name as the wrapper writes it, with ``LINE-`` resolved."""
    return line + name[len("LINE"):] if name.startswith("LINE-") else name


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


def glibc_floor(installer_text, asset):
    """The glibc floor cargo-dist's installer applies to ``asset``, as
    ``"<major> <minor>"``. cargo-dist 0.22 writes, for each gnu target:

        _archive="<asset>"
        if ! check_glibc "<major>" "<minor>"; then
    """
    found = re.search(
        r'_archive="' + re.escape(asset) + r'"\s*\n[\s#]*if ! check_glibc "([0-9]+)" "([0-9]+)"',
        installer_text,
    )
    if not found:
        raise PinError(f"the installer carries no glibc floor for {asset}")
    return f"{found.group(1)} {found.group(2)}"


def stamp(text, tag, digests, floors=None):
    """Replace the placeholders in ``text``; ``digests`` maps asset name (as
    written, ``LINE-`` included) to SHA-256 for every asset ``text`` names,
    ``floors`` asset name to glibc floor for every gnu archive it names."""
    text = text.replace(TAG_PLACEHOLDER, tag).replace(LINE_PLACEHOLDER, line_of(tag))
    text = DIGEST_PLACEHOLDER.sub(lambda m: digests[m.group(1)], text)
    return GLIBC_PLACEHOLDER.sub(lambda m: floors[m.group(1)], text)


def pin(wrapper, tag, assets):
    # Bytes, not read_text(): keep the wrapper's line endings as they are.
    text = wrapper.read_bytes().decode("utf-8")
    name = wrapper.name
    if TAG_PLACEHOLDER not in text:
        raise PinError(f"{name} carries no {TAG_PLACEHOLDER}; it would not be pinned to {tag}")
    if "releases/latest" in text:
        raise PinError(f"{name} mentions releases/latest; it must name its release")
    line = line_of(tag)
    digests = {}
    for written in sorted(set(DIGEST_PLACEHOLDER.findall(text))):
        asset = asset_name(written, line)
        path = assets / asset
        if not path.exists() and not path.is_symlink():
            raise PinError(f"{name} pins {asset}, which is not among the release assets")
        digests[written] = sha256_of(path)
    floors = {}
    wanted = sorted(set(GLIBC_PLACEHOLDER.findall(text)))
    if wanted:
        installer = assets / f"{line}-installer.sh"
        sha256_of(installer)  # present and a regular file
        installer_text = installer.read_bytes().decode("utf-8")
        for written in wanted:
            floors[written] = glibc_floor(installer_text, asset_name(written, line))
    out = stamp(text, tag, digests, floors)
    left = sorted(set(ANY_PLACEHOLDER.findall(out)))
    if left:
        raise PinError(f"{name} has unknown placeholders: {', '.join(left)}")
    return out


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--tag", required=True)
    parser.add_argument("--assets", required=True, type=Path)
    parser.add_argument("--out", type=Path, help="where to write the stamped wrappers (default: --assets)")
    parser.add_argument("wrappers", nargs="+", type=Path)
    args = parser.parse_args(argv)
    try:
        if not RUNNER_TAG.match(args.tag):
            raise PinError(f"{args.tag!r} is not a runner release tag (opendash-v<version> or pidash-v<version>)")
        # Stamp everything first, so a failure writes nothing.
        stamped = [(w.name, pin(w, args.tag, args.assets)) for w in args.wrappers]
    except (PinError, OSError) as err:
        print(f"pin_install_wrappers: {err}", file=sys.stderr)
        return 1
    out_dir = args.out or args.assets
    out_dir.mkdir(parents=True, exist_ok=True)
    for name, text in stamped:
        out = out_dir / name
        with out.open("w", encoding="utf-8", newline="") as f:
            f.write(text)
        if name.endswith(".sh"):
            out.chmod(0o755)
        print(f"pinned {name} to {args.tag}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
