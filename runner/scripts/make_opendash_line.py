#!/usr/bin/env python3
# Copyright (c) 2023-present AI Republic, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
"""Build the opendash release line's assets from the pidash line's.

Rename design §5 "P2, rev 5": a ``pidash-v*`` release carries the ``pidash``
archives, which hold both commands (``pidash`` and ``opendash``), and
cargo-dist's ``pidash-installer.*``. An ``opendash-v*`` release carries
``opendash`` only. cargo-dist builds one app, so the release workflow runs
this on the built ``pidash`` assets to derive the ``opendash`` ones:

    python3 -I runner/scripts/make_opendash_line.py \\
        --assets candidate/files --out candidate/tags/opendash-v0.1.41

For every ``pidash-<target>.tar.xz`` / ``.zip`` in ``--assets`` it writes
``opendash-<target>.<ext>`` holding the same files minus ``pidash[.exe]``
(the tarball's top directory renamed to ``opendash-<target>``), with its
``.sha256`` in cargo-dist's format. It derives ``opendash-installer.sh`` and
``opendash-installer.ps1`` from cargo-dist's ``pidash-installer.*``: the app
name, its tag, archive names, binary list, receipt location and install-dir
variable are rewritten by fixed rules, each of which must apply, and the
result must not mention ``pidash`` anywhere. A new cargo-dist that writes its
installers differently therefore fails the release here instead of
publishing a half-converted installer. The MSI is not derived (the opendash
line ships no MSI yet).

Nothing is written unless every asset converts.
"""

import argparse
import hashlib
import io
import re
import sys
import tarfile
import zipfile
from pathlib import Path

ARCHIVE = re.compile(r"^pidash-([A-Za-z0-9_]+-[A-Za-z0-9_-]+)\.(tar\.xz|zip)$")


class ConvertError(Exception):
    pass


def sha256_line(data, name):
    """cargo-dist's ``.sha256`` file: ``<hex> *<name>``."""
    return f"{hashlib.sha256(data).hexdigest()} *{name}\n"


def convert_tarball(data, target):
    """A ``pidash-<target>.tar.xz`` as ``opendash-<target>.tar.xz`` bytes."""
    old_top, new_top = f"pidash-{target}", f"opendash-{target}"
    out = io.BytesIO()
    found_opendash = False
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:xz") as src, tarfile.open(
        fileobj=out, mode="w:xz", format=tarfile.PAX_FORMAT
    ) as dst:
        for member in src.getmembers():
            name = member.name.rstrip("/")
            if name != old_top and not name.startswith(old_top + "/"):
                raise ConvertError(f"{old_top}.tar.xz has {member.name} outside {old_top}/")
            if member.issym() or member.islnk():
                raise ConvertError(f"{old_top}.tar.xz has a link, {member.name}")
            rel = name[len(old_top) :]
            if rel == "/pidash":
                continue
            if rel == "/opendash":
                if not member.isfile():
                    raise ConvertError(f"{old_top}.tar.xz: opendash is not a regular file")
                found_opendash = True
            new = tarfile.TarInfo(new_top + rel)
            for attr in ("mode", "mtime", "uid", "gid", "uname", "gname", "type", "size"):
                setattr(new, attr, getattr(member, attr))
            dst.addfile(new, src.extractfile(member) if member.isfile() else None)
    if not found_opendash:
        raise ConvertError(f"{old_top}.tar.xz holds no opendash executable")
    return out.getvalue()


def convert_zip(data, target):
    """A ``pidash-<target>.zip`` as ``opendash-<target>.zip`` bytes (files at
    the top, as cargo-dist lays out the Windows zip)."""
    out = io.BytesIO()
    found_opendash = False
    with zipfile.ZipFile(io.BytesIO(data)) as src, zipfile.ZipFile(out, "w") as dst:
        for info in src.infolist():
            if info.filename == "pidash.exe":
                continue
            if info.filename == "opendash.exe":
                found_opendash = True
            dst.writestr(info, src.read(info.filename))
    if not found_opendash:
        raise ConvertError(f"pidash-{target}.zip holds no opendash.exe")
    return out.getvalue()


# (description, pattern, replacement, minimum matches). Each rule must apply
# at least that often, so a changed cargo-dist template fails loudly.
SH_RULES = [
    ("app name", r'APP_NAME="pidash"', 'APP_NAME="opendash"', 1),
    # A release build names its tag (pidash-v<version>); a local
    # `cargo dist build` without an announced tag names v<version>.
    ("tag in URLs", r"/releases/download/(?:pidash-)?v(?=[0-9])", "/releases/download/opendash-v", 1),
    ("receipt home", r'RECEIPT_HOME="\$\{HOME\}/\.config/pidash"', 'RECEIPT_HOME="${HOME}/.config/opendash"', 1),
    ("receipt app", r'"app_name":"pidash"', '"app_name":"opendash"', 1),
    ("installer name", r"pidash-installer\.sh", "opendash-installer.sh", 1),
    ("title", r"The installer for pidash ", "The installer for opendash ", 1),
    ("archive names", r'"pidash-([A-Za-z0-9_]+-[A-Za-z0-9_-]+\.(?:tar\.xz|zip))"', r'"opendash-\1"', 2),
    ("binary list", r'_bins="opendash pidash"', '_bins="opendash"', 1),
    ("binary list (exe)", r'_bins="opendash\.exe pidash\.exe"', '_bins="opendash.exe"', 1),
    ("binary array", r"""_bins_js_array='"opendash","pidash"'""", """_bins_js_array='"opendash"'""", 1),
    ("binary array (exe)", r"""_bins_js_array='"opendash\.exe","pidash\.exe"'""", """_bins_js_array='"opendash.exe"'""", 1),
    ("install dir variable", r"\bPIDASH_INSTALL_DIR\b", "OPENDASH_INSTALL_DIR", 1),
]

PS1_RULES = [
    ("app name", r"\$app_name = 'pidash'", "$app_name = 'opendash'", 1),
    ("tag in URLs", r"/releases/download/(?:pidash-)?v(?=[0-9])", "/releases/download/opendash-v", 1),
    ("receipt home", r'\$receipt_home = "\$\{env:LOCALAPPDATA\}\\pidash"', r'$receipt_home = "${env:LOCALAPPDATA}\\opendash"', 1),
    ("receipt app", r'"app_name":"pidash"', '"app_name":"opendash"', 1),
    ("receipt file", r"pidash-receipt\.json", "opendash-receipt.json", 1),
    ("title", r"The installer for pidash ", "The installer for opendash ", 1),
    ("archive names", r'"pidash-([A-Za-z0-9_]+-[A-Za-z0-9_-]+\.(?:tar\.xz|zip))"', r'"opendash-\1"', 1),
    ("binary list", r'"bins" = @\("opendash\.exe", "pidash\.exe"\)', '"bins" = @("opendash.exe")', 1),
    ("update temp name", r"pidash-update\.exe", "opendash-update.exe", 1),
    ("install dir variable", r"\bPIDASH_INSTALL_DIR\b", "OPENDASH_INSTALL_DIR", 1),
]
# A rule that matches nothing is not always a changed template: the ps1
# installer names no installer file of its own.
SH_OPTIONAL = set()
PS1_OPTIONAL = {"receipt file"}


def convert_installer(text, rules, optional, name):
    for description, pattern, replacement, minimum in rules:
        text, count = re.subn(pattern, replacement, text)
        if count < minimum and description not in optional:
            raise ConvertError(
                f"{name}: rule {description!r} matched {count} time(s), expected at least "
                f"{minimum}; cargo-dist's installer changed, review the rules"
            )
    left = [
        f"  {i}: {line.strip()}"
        for i, line in enumerate(text.splitlines(), 1)
        if re.search(r"pidash", line, re.IGNORECASE)
    ]
    if left:
        raise ConvertError(f"{name} still names pidash after conversion:\n" + "\n".join(left[:20]))
    return text


def convert(assets):
    """Every output file of the opendash line, as ``{name: bytes}``."""
    out = {}
    archives = sorted(p for p in assets.iterdir() if ARCHIVE.match(p.name))
    if not archives:
        raise ConvertError(f"no pidash-<target> archives in {assets}")
    for path in archives:
        target, ext = ARCHIVE.match(path.name).groups()
        data = path.read_bytes()
        new = convert_tarball(data, target) if ext == "tar.xz" else convert_zip(data, target)
        name = f"opendash-{target}.{ext}"
        out[name] = new
        out[name + ".sha256"] = sha256_line(new, name).encode()
    for src, rules, optional in (
        ("pidash-installer.sh", SH_RULES, SH_OPTIONAL),
        ("pidash-installer.ps1", PS1_RULES, PS1_OPTIONAL),
    ):
        path = assets / src
        if not path.is_file():
            raise ConvertError(f"{src} is missing from {assets}")
        # Bytes, not read_text(): keep the installer's line endings.
        text = path.read_bytes().decode("utf-8")
        dst = src.replace("pidash-", "opendash-", 1)
        out[dst] = convert_installer(text, rules, optional, src).encode("utf-8")
    return out


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--assets", required=True, type=Path, help="the pidash line's assets")
    parser.add_argument("--out", required=True, type=Path, help="where to write the opendash line's")
    args = parser.parse_args(argv)
    try:
        files = convert(args.assets)
    except (ConvertError, OSError, tarfile.TarError, zipfile.BadZipFile) as err:
        print(f"make_opendash_line: {err}", file=sys.stderr)
        return 1
    args.out.mkdir(parents=True, exist_ok=True)
    for name, data in sorted(files.items()):
        path = args.out / name
        path.write_bytes(data)
        if name.endswith(".sh"):
            path.chmod(0o755)
        print(f"wrote {name}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
