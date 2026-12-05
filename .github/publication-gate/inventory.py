#!/usr/bin/env python3
# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""History and artifact inventory, run with the publication gate's scanner.

The gate scans what a release publishes. This tool covers what is already
public: the tracked tree, every blob reachable from the given refs, and the
design-doc dispositions recorded in INVENTORY.md next to this file.

Subcommands (all exit non-zero on findings):

  tree [--denylist-env VAR]                the tracked tree passes the scanner
  history [--denylist-env VAR] [REF...]    every reachable blob passes it
                                           (default: all local refs)
  design-docs                              every .ai_design/ file has a
                                           disposition and obeys it; kept and
                                           redacted docs carry no private detail

history refuses a shallow clone, which would hide old commits. A clean result
says when no denylist was applied: the generic rules alone are not clearance.

Findings name the rule, the commit and the path, never the matched value.
"""

from __future__ import annotations

import argparse
import io
import pathlib
import re
import subprocess
import sys

# Run with python -I like gate.py; load the gate from this directory only.
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import gate  # noqa: E402

REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]
INVENTORY_PATH = ".github/publication-gate/INVENTORY.md"
DESIGN_DIR = ".ai_design/"
DISPOSITIONS = {"keep", "redacted", "removed"}
_ROW = re.compile(r"^\|\s*`(\.ai_design/[^`]+)`\s*\|\s*(\w+)\s*\|")

# The private detail INVENTORY.md's redaction rules name, as patterns a kept or
# redacted doc must not match. The overlay's names are public (see INVENTORY.md,
# "keep"); a source line inside it, its issue keys and its secret-store
# parameters are not. The key prefix is joined so this file never matches it.
_OVERLAY_ROOT = r"(?:rust-cloud|cloud-api|pidash-cloud|pi_dash_cloud)/"
PRIVATE_DETAIL = (
    ("private-issue-key", re.compile(r"\b" + "PRIVATE" + "PI1" + r"-\d+\b")),
    ("overlay-source-line", re.compile(
        r"\b" + _OVERLAY_ROOT + r"[^\s`|]*:\d|\b[Oo]verlay\s+`[^`]+:\d")),
    ("secret-store-parameter", re.compile(
        r"\bSSM\s+`[A-Z][A-Z0-9_*]*`|`[A-Z][A-Z0-9_*]*` parameters? (?:from|in) SSM\b")),
)


class ShallowClone(RuntimeError):
    """History in a shallow clone stops at the graft, so a scan would miss commits."""


def _git(repo_root, *args, input=None):
    return subprocess.run(
        ["git", "-C", str(repo_root), *args], input=input, capture_output=True, check=True
    ).stdout


def tracked_files(repo_root=REPO_ROOT):
    out = _git(repo_root, "ls-files", "-z")
    return sorted(p for p in out.decode("utf-8", "surrogateescape").split("\0") if p)


def scan_tree(repo_root=REPO_ROOT, denylist=(), allowlist=None):
    """Every tracked file, as it is in the working tree, through the gate's scanner."""
    root = pathlib.Path(repo_root)
    allowlist = gate.load_allowlist(root) if allowlist is None else allowlist
    findings = []
    ctx = {"denylist": list(denylist), "allowlist": allowlist, "findings": findings}
    for rel in tracked_files(root):
        path = root / rel
        if path.is_symlink() or not path.is_file():
            # A tracked symlink is published as its target text; a deleted
            # file is not in the tree being checked.
            if path.is_symlink():
                gate._scan_name(rel, rel, ctx)
                gate._scan_stream(io.BytesIO(str(path.readlink()).encode()), rel, ctx)
            continue
        gate._scan_name(rel, rel, ctx)
        with open(path, "rb") as fh:
            gate._scan_stream(fh, rel, ctx)
    return gate._withhold_marked_locations(findings, list(denylist))


def is_shallow(repo_root):
    return _git(repo_root, "rev-parse", "--is-shallow-repository").strip() == b"true"


def _reachable_blobs(repo_root, refs):
    """(blob sha, first path seen or "") for every blob reachable from refs.

    A blob a tag or ref points at directly has no path; it is still scanned.
    """
    out = _git(repo_root, "rev-list", "--objects", *refs)
    seen = {}
    for line in out.decode("utf-8", "surrogateescape").splitlines():
        sha, _, path = line.partition(" ")
        if sha not in seen or (path and not seen[sha]):
            seen[sha] = path
    kinds = _git(repo_root, "cat-file", "--batch-check=%(objectname) %(objecttype)",
                 input="\n".join(seen).encode()).decode().split("\n")
    return [(sha, seen[sha]) for sha, _, kind in (k.partition(" ") for k in kinds if k) if kind == "blob"]


def _blob_commit(repo_root, refs, path, blob):
    """The oldest commit on refs that holds blob at path, for the report."""
    out = _git(repo_root, "log", "--reverse", "--format=%H", "--find-object=" + blob, *refs, "--", path)
    first = out.decode().split()
    return first[0] if first else "(unknown)"


def scan_history(repo_root=REPO_ROOT, refs=("--all",), denylist=(), allowlist=None, progress=None):
    """Scan every blob reachable from refs. Returns (blob count, findings).

    Only digest allowlist entries apply: a path entry vouches for the file at
    that path today, not for every older blob that once sat there.
    """
    if is_shallow(repo_root):
        raise ShallowClone(f"{repo_root} is a shallow clone; fetch full history (git fetch --unshallow)")
    allowlist = gate.load_allowlist(repo_root) if allowlist is None else allowlist
    allowlist = [(rule, target) for rule, target in allowlist if target.startswith("sha256:")]
    blobs = _reachable_blobs(repo_root, list(refs))
    findings = []
    proc = subprocess.Popen(["git", "-C", str(repo_root), "cat-file", "--batch"],
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    try:
        for n, (sha, path) in enumerate(blobs, 1):
            proc.stdin.write(sha.encode() + b"\n")
            proc.stdin.flush()
            header = proc.stdout.readline().split()
            if len(header) != 3:
                raise RuntimeError(f"git cat-file could not read blob {sha}: {b' '.join(header).decode()}")
            data = proc.stdout.read(int(header[2]))
            proc.stdout.read(1)
            found = []
            ctx = {"denylist": list(denylist), "allowlist": allowlist, "findings": found}
            location = path or f"(blob {sha[:12]}, no path)"
            if path:
                gate._scan_name(path, path, ctx)
            gate._scan_stream(io.BytesIO(data), location, ctx)
            for f in gate._withhold_marked_locations(found, list(denylist)):
                commit = _blob_commit(repo_root, list(refs), path, sha)[:12] if path else "(a ref)"
                f.detail += f"; blob {sha[:12]}, first in commit {commit}"
                findings.append(f)
            if progress and n % 5000 == 0:
                progress(f"{n}/{len(blobs)} blobs")
    finally:
        proc.stdin.close()
        proc.wait()
    return len(blobs), findings


def design_dispositions(repo_root=REPO_ROOT):
    """{path: disposition} from the design-doc table in INVENTORY.md."""
    rows = {}
    text = (pathlib.Path(repo_root) / INVENTORY_PATH).read_text()
    for line in text.splitlines():
        m = _ROW.match(line)
        if m:
            rows[m.group(1)] = m.group(2)
    return rows


def design_doc_problems(repo_root=REPO_ROOT):
    """Every tracked .ai_design/ file is listed; removed files are gone."""
    rows = design_dispositions(repo_root)
    present = {p for p in tracked_files(repo_root) if p.startswith(DESIGN_DIR)}
    problems = [f"{p}: no disposition in {INVENTORY_PATH}" for p in sorted(present - rows.keys())]
    for path, disposition in sorted(rows.items()):
        if disposition not in DISPOSITIONS:
            problems.append(f"{path}: unknown disposition '{disposition}'")
        elif disposition == "removed" and path in present:
            problems.append(f"{path}: marked removed but still in the tree")
        elif disposition != "removed" and path not in present:
            problems.append(f"{path}: marked {disposition} but not in the tree")
        elif disposition != "removed":
            text = (pathlib.Path(repo_root) / path).read_text(errors="replace")
            for number, line in enumerate(text.splitlines(), 1):
                for rule, pattern in PRIVATE_DETAIL:
                    if pattern.search(line):
                        problems.append(f"{path}:{number}: {rule} (marked {disposition})")
    return problems


def summary(label, findings, denylist):
    if findings:
        return f"{label}: {len(findings)} finding(s)"
    return f"{label}: clean" if denylist else f"{label}: clean (generic rules only; no denylist applied)"


def main(argv=None):
    parser = argparse.ArgumentParser(prog="inventory.py", description=__doc__.split("\n\n")[0])
    sub = parser.add_subparsers(dest="cmd", required=True)
    for name in ("tree", "history"):
        p = sub.add_parser(name)
        p.add_argument("--denylist-env")
    sub.choices["history"].add_argument("refs", nargs="*")
    sub.add_parser("design-docs")
    args = parser.parse_args(argv)

    if args.cmd == "design-docs":
        problems = design_doc_problems()
        for p in problems:
            print(f"::error::{p}")
        print("design docs dispositioned" if not problems else f"{len(problems)} problem(s)")
        return 1 if problems else 0

    denylist = gate.denylist_from_env(args.denylist_env) if args.denylist_env else []
    if args.cmd == "tree":
        findings = scan_tree(denylist=denylist)
        label = "tracked tree"
    else:
        refs = args.refs or ["--all"]
        try:
            count, findings = scan_history(refs=refs, denylist=denylist,
                                           progress=lambda m: print(m, file=sys.stderr))
        except ShallowClone as exc:
            print(f"::error::{exc}")
            return 2
        label = f"{count} reachable blobs from {' '.join(refs)}"
    for f in findings:
        print(f"::error::{f}")
    print(summary(label, findings, denylist))
    return 1 if findings else 0


if __name__ == "__main__":
    sys.exit(main())
