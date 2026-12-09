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
                                           disposition and obeys it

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


def _reachable_blobs(repo_root, refs):
    """(blob sha, first path seen) for every blob reachable from refs."""
    out = _git(repo_root, "rev-list", "--objects", *refs)
    seen = {}
    for line in out.decode("utf-8", "surrogateescape").splitlines():
        sha, _, path = line.partition(" ")
        if path and sha not in seen:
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
    """Scan every blob reachable from refs. Returns (blob count, findings)."""
    allowlist = gate.load_allowlist(repo_root) if allowlist is None else allowlist
    blobs = _reachable_blobs(repo_root, list(refs))
    findings = []
    proc = subprocess.Popen(["git", "-C", str(repo_root), "cat-file", "--batch"],
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    try:
        for n, (sha, path) in enumerate(blobs, 1):
            proc.stdin.write(sha.encode() + b"\n")
            proc.stdin.flush()
            header = proc.stdout.readline().split()
            data = proc.stdout.read(int(header[2]))
            proc.stdout.read(1)
            found = []
            ctx = {"denylist": list(denylist), "allowlist": allowlist, "findings": found}
            gate._scan_name(path, path, ctx)
            gate._scan_stream(io.BytesIO(data), path, ctx)
            for f in gate._withhold_marked_locations(found, list(denylist)):
                f.detail += f"; blob {sha[:12]}, first in commit {_blob_commit(repo_root, list(refs), path, sha)[:12]}"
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
    return problems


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
        count, findings = scan_history(refs=args.refs or ["--all"], denylist=denylist,
                                       progress=lambda m: print(m, file=sys.stderr))
        label = f"{count} reachable blobs"
    for f in findings:
        print(f"::error::{f}")
    print(f"{label}: clean" if not findings else f"{label}: {len(findings)} finding(s)")
    return 1 if findings else 0


if __name__ == "__main__":
    sys.exit(main())
