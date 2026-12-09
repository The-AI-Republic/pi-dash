#!/usr/bin/env python3
# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""Maintainer pre-push scanner.

Refuses a push when anything it would make public holds a credential or a
denylisted marker. It scans every object the remote does not have yet, not
only the new tip:

  - every new commit, including the ones between the old and the new tip:
    its message and its author and committer identities;
  - every new tree: the name of each entry, so a rename to a leaky path is
    caught even when the file's content is already public;
  - every new blob, with the publication gate's content scanner, which opens
    archives, compressed data and image layers and matches UTF-16 text;
  - every new annotated tag: its name, its message and its tagger;
  - the name of every ref being pushed.

What the remote already has is not scanned again: refusing the push could
not unpublish it. That is read from the remote itself (`git ls-remote`, the
same list of refs `git push` negotiates with), never from local
remote-tracking refs, which go stale when someone else rewrites a branch. If
the remote cannot be listed, only the old value of each pushed ref counts as
public, and everything else is scanned.

As a git pre-push hook it reads `<local ref> <local sha> <remote ref>
<remote sha>` lines on stdin. To check before pushing, name the refs:

  prepush.py --ref HEAD:refs/heads/my-branch origin

The denylist is the private list of markers the publication gate uses. It
never lives in this repository. It comes from --denylist-file, the git
config `publication-gate.denylistFile`, or the base64 `PUBLICATION_DENYLIST`
environment variable, and the scanner refuses to run without one. See
README.md next to this file.
"""

from __future__ import annotations

import argparse
import base64
import importlib.util
import io
import os
import pathlib
import re
import subprocess
import sys
import typing

HERE = pathlib.Path(__file__).resolve().parent


def _load_gate():
    # Loaded by path: the hook runs this file with `python -I`, which keeps
    # the script's directory off sys.path. Registered before it runs, as
    # its dataclasses look their module up in sys.modules.
    name = "_publication_gate"
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, HERE / "gate.py")
        sys.modules[name] = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(sys.modules[name])
    return sys.modules[name]


gate = _load_gate()

DENYLIST_ENV = "PUBLICATION_DENYLIST"
DENYLIST_CONFIG = "publication-gate.denylistFile"
_SHA = re.compile(r"[0-9a-f]{40}(?:[0-9a-f]{24})?")


class Update(typing.NamedTuple):
    local_ref: str
    local_sha: str
    remote_ref: str
    remote_sha: str


def _is_zero(sha):
    return set(sha) == {"0"}


def parse_updates(text):
    """The ref updates git hands a pre-push hook on stdin."""
    updates = []
    for number, line in enumerate(text.splitlines(), 1):
        if not line.strip():
            continue
        parts = line.split()
        if len(parts) != 4 or not (_SHA.fullmatch(parts[1]) and _SHA.fullmatch(parts[3])):
            raise ValueError(f"pre-push input line {number} is not '<local ref> <sha> <remote ref> <sha>'")
        updates.append(Update(*parts))
    return updates


def _git(repo, *args, input=None):
    done = subprocess.run(["git", "-C", repo, *args], input=input, capture_output=True, check=False)
    if done.returncode != 0:
        raise RuntimeError(f"git {args[0]} failed: {done.stderr.decode(errors='replace').strip()}")
    return done.stdout


def _present(repo, shas):
    """The shas, in order and without repeats, that this repository holds."""
    shas = list(dict.fromkeys(shas))
    if not shas:
        return []
    out = _git(repo, "cat-file", "--batch-check=%(objectname)", input=("\n".join(shas) + "\n").encode())
    held = {line.split()[0] for line in out.decode().splitlines() if not line.endswith(" missing")}
    return [sha for sha in shas if sha in held]


def advertised(repo, remote):
    """The tips the remote holds now, or None when it cannot be listed.

    Asked of the remote, not read from refs/remotes/: a tracking ref still
    names a commit after another clone force-pushed it away, and trusting it
    would skip that commit while git uploads it again.
    """
    done = subprocess.run(["git", "-C", repo, "ls-remote", "--", remote], capture_output=True, check=False)
    if done.returncode != 0:
        return None
    return [line.split()[0] for line in done.stdout.decode(errors="replace").splitlines() if _SHA.match(line)]


def objects_to_push(repo, remote, updates, url=None):
    """(sha, type, path) of every object the push would give the remote.

    The same walk `git push` makes: everything reachable from the new tips
    and not from what the remote advertises.
    """
    tips = [u.local_sha for u in updates if not _is_zero(u.local_sha)]
    if not tips:
        return []
    have = [u.remote_sha for u in updates if not _is_zero(u.remote_sha)]
    have += advertised(repo, url or remote) or []
    lines = tips + [f"^{sha}" for sha in _present(repo, have)]
    listing = _git(repo, "rev-list", "--objects", "--stdin", input=("\n".join(lines) + "\n").encode())
    shas, paths = [], {}
    for line in listing.decode("utf-8", "surrogateescape").splitlines():
        sha, _, path = line.partition(" ")
        shas.append(sha)
        paths[sha] = path
    if not shas:
        return []
    types = _git(repo, "cat-file", "--batch-check=%(objectname) %(objecttype)", input=("\n".join(shas) + "\n").encode())
    objects = []
    for line in types.decode().splitlines():
        sha, _, kind = line.partition(" ")
        if kind not in ("commit", "tree", "blob", "tag") or sha not in paths:
            # Fail closed: an object this walk cannot name is not known clean.
            raise RuntimeError(f"cannot classify object {sha[:12]} in the push ({kind or 'no type'})")
        objects.append((sha, kind, paths[sha]))
    return objects


class _Limited(io.RawIOBase):
    """Exactly `size` bytes of a stream, then end of file."""

    def __init__(self, fh, size):
        self._fh, self._left = fh, size

    def readable(self):
        return True

    def readinto(self, buf):
        if self._left <= 0:
            return 0
        data = self._fh.read(min(len(buf), self._left))
        if not data:
            raise EOFError("git cat-file ended early")
        buf[: len(data)] = data
        self._left -= len(data)
        return len(data)

    def drain(self):
        while self._left > 0 and self.readinto(bytearray(min(self._left, 1 << 20))):
            pass


class _Objects:
    """Object contents streamed from one `git cat-file --batch` process."""

    def __init__(self, repo):
        self._proc = subprocess.Popen(
            ["git", "-C", repo, "cat-file", "--batch"], stdin=subprocess.PIPE, stdout=subprocess.PIPE
        )

    def scan(self, sha, read):
        """Return read(stream) on the object's content, then skip what it left."""
        self._proc.stdin.write(sha.encode() + b"\n")
        self._proc.stdin.flush()
        header = self._proc.stdout.readline().split()
        if len(header) != 3:
            raise RuntimeError(f"git cat-file cannot read object {sha}")
        body = _Limited(self._proc.stdout, int(header[2]))
        try:
            return read(body)
        finally:
            body.drain()
            self._proc.stdout.read(1)

    def close(self):
        self._proc.stdin.close()
        self._proc.stdout.close()
        self._proc.wait()


def _tree_entries(raw, hash_len=20):
    """Entry names of a raw tree object: `<mode> <name>\\0<binary id>` each."""
    names, pos = [], 0
    while pos < len(raw):
        space = raw.index(b" ", pos)
        nul = raw.index(b"\0", space)
        names.append(raw[space + 1 : nul].decode("utf-8", "surrogateescape"))
        pos = nul + 1 + hash_len
    if pos != len(raw):
        raise RuntimeError("malformed tree object")
    return names


def _scan_object_text(stream, location, ctx):
    # The raw object: message, identities and, for a tag, its name.
    gate._scan_content(stream, location, ctx)


def _note(findings, start, where):
    # The object id says where to look (`git log --all --find-object=<id>`)
    # without repeating the path, which a denylist finding withholds.
    for f in findings[start:]:
        f.detail = f"{f.detail}; {where}"


def scan_push(repo, remote, updates, denylist, allowlist, url=None):
    """Findings for everything the push would publish; empty when it is clean.

    `url` is where the push goes (git hands it to the hook); the remote's
    current refs are listed from there, or from `remote` when it is None.
    """
    findings = []
    ctx = {"denylist": denylist, "allowlist": allowlist, "findings": findings}
    for u in updates:
        if not _is_zero(u.local_sha):
            start = len(findings)
            gate._scan_name(u.remote_ref, u.remote_ref, ctx)
            _note(findings, start, "in the name of the pushed ref")
    objects = objects_to_push(repo, remote, updates, url)
    reader = _Objects(repo)
    try:
        for sha, kind, path in objects:
            start = len(findings)
            short = sha[:12]
            if kind == "blob":
                reader.scan(sha, lambda body: gate._scan_stream(body, path or short, ctx))
                _note(findings, start, f"blob {short}")
            elif kind == "tree":
                for name in _tree_entries(reader.scan(sha, lambda body: body.readall()), len(sha) // 2):
                    where = f"{path}/{name}" if path else name
                    gate._scan_name(name, where, ctx)
                _note(findings, start, f"a name in tree {short}")
            elif kind in ("commit", "tag"):
                reader.scan(sha, lambda body: _scan_object_text(io.BufferedReader(body), f"{kind} {short}", ctx))
                _note(findings, start, f"{kind} {short}")
    finally:
        reader.close()
    return gate._withhold_marked_locations(findings, denylist)


def self_test(denylist):
    """The gate's self-test, plus the paths this scanner adds.

    Plants each marker (and a synthetic credential) in a commit, a tag and a
    tree entry name, and proves each one is caught, so a scanner that stopped
    reading object text or tree names refuses the push instead of passing it.
    """
    if not gate.self_test(denylist):
        return False

    def found(scan, leak):
        ctx = {"denylist": [leak] if leak in denylist else [], "allowlist": [], "findings": []}
        scan(ctx)
        return bool(ctx["findings"])

    ident = b"Planted <planted@example.invalid> 0 +0000"
    zero = b"0" * 40
    # Joined at runtime so neither this file nor its bytecode holds a match.
    credential = "".join(["gh", "p_", "Zz9" * 12])
    for leak in [credential, *denylist]:
        text = leak.encode()
        commit = b"tree " + zero + b"\nauthor " + ident + b"\ncommitter " + ident + b"\n\nplanted " + text + b"\n"
        tag = b"object " + zero + b"\ntype commit\ntag planted\ntagger " + ident + b"\n\nplanted " + text + b"\n"
        for kind, body in (("commit", commit), ("tag", tag)):
            if not found(lambda ctx: _scan_object_text(io.BytesIO(body), f"self-test {kind}", ctx), leak):
                return False
        if leak in denylist:
            tree = b"100644 readme.txt\0" + b"\0" * 20 + b"40000 x-" + text + b"\0" + b"\0" * 20

            def names(ctx):
                for name in _tree_entries(tree):
                    gate._scan_name(name, "self-test tree", ctx)

            if not found(names, leak):
                return False
    return True


def _denylist_from_file(path):
    text = pathlib.Path(path).expanduser().read_text(encoding="utf-8")
    return [line.strip() for line in text.splitlines() if line.strip() and not line.strip().startswith("#")]


def load_denylist(repo, path, env):
    if not path:
        done = subprocess.run(
            ["git", "-C", repo, "config", "--path", DENYLIST_CONFIG], capture_output=True, check=False
        )
        path = done.stdout.decode().strip()
    if path:
        return _denylist_from_file(path)
    # The same form as the gate's CI secret: base64 of one marker per line.
    raw = env.get(DENYLIST_ENV, "")
    if not raw.strip():
        return []
    text = base64.b64decode(raw, validate=False).decode("utf-8")
    return [line.strip() for line in text.splitlines() if line.strip() and not line.strip().startswith("#")]


def _updates_from_refs(repo, specs):
    updates = []
    for spec in specs:
        local, _, remote_ref = spec.partition(":")
        if not local or local.startswith("-"):
            raise ValueError(f"--ref {spec!r}: the local name must be a ref or commit, not an option")
        sha = _git(repo, "rev-parse", "--verify", f"{local}^{{object}}").decode().strip()
        if not remote_ref:
            remote_ref = _git(repo, "rev-parse", "--symbolic-full-name", local).decode().strip() or local
        updates.append(Update(local, sha, remote_ref, "0" * len(sha)))
    return updates


def main(argv=None, stdin=None, env=None):
    env = os.environ if env is None else env
    parser = argparse.ArgumentParser(prog="prepush.py", description=__doc__.split("\n\n")[0])
    parser.add_argument("remote", help="remote name or URL (git passes both to a pre-push hook)")
    parser.add_argument("url", nargs="?")
    parser.add_argument("--repo", default=".", help="repository to scan (default: the current one)")
    parser.add_argument("--denylist-file", help=f"one marker per line (default: git config {DENYLIST_CONFIG})")
    parser.add_argument(
        "--ref", action="append", default=[], metavar="LOCAL[:REMOTE]", help="check this ref instead of reading stdin"
    )
    args = parser.parse_args(argv)

    try:
        denylist = load_denylist(args.repo, args.denylist_file, env)
    except (OSError, ValueError) as err:
        print(f"pre-push scan: cannot read the denylist ({type(err).__name__}); push refused", file=sys.stderr)
        return 1
    if not denylist:
        print(
            f"pre-push scan: no denylist (--denylist-file, git config {DENYLIST_CONFIG} or {DENYLIST_ENV}); "
            "refusing to scan without it, push refused",
            file=sys.stderr,
        )
        return 1
    try:
        if not self_test(denylist):
            print("pre-push scan: scanner self-test failed: a planted leak was not rejected; push refused", file=sys.stderr)
            return 1
        if args.ref:
            updates = _updates_from_refs(args.repo, args.ref)
        else:
            updates = parse_updates((stdin or sys.stdin).read())
        findings = scan_push(args.repo, args.remote, updates, denylist, gate.load_allowlist(), url=args.url)
    except (RuntimeError, ValueError, EOFError) as err:
        print(f"pre-push scan: {err}; push refused", file=sys.stderr)
        return 1
    except Exception as err:  # noqa: BLE001 - any failure refuses the push
        # Only the type: the message of an archive reader's error can quote
        # a member name, which may hold a marker.
        print(f"pre-push scan: the scanner failed ({type(err).__name__}); push refused", file=sys.stderr)
        return 1

    for f in findings:
        print(f"pre-push scan: {f}", file=sys.stderr)
    if findings:
        print(
            f"pre-push scan: {len(findings)} finding(s); push refused. Rewrite the history that holds them "
            "(a later commit that deletes a leak still publishes it).",
            file=sys.stderr,
        )
        return 1
    print("pre-push scan clean", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
