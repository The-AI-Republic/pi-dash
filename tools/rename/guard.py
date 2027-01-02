# Copyright (c) 2023-present AI Republic, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
"""`rename-guard`: CI check for PRs labelled `rename`.

Fail (exit 1) when, between `--base` and `--head`:

1. a migration file is added or edited (`rust-api/crates/migration/`,
   `rust-cloud/crates/cloud-migration/`, or any `migrations/` directory).
   For a `--phase code` PR only, a `Cargo.toml` directly under those dirs is
   exempt: the code phase necessarily adds dependency `package =` keys there
   (design §6.1 slot), and check 3 below pins its exact content;
2. the occurrence count of any frozen string changes. Frozen strings come
   from `docs/rename/frozen-identifiers.md` (see `tools/rename/rename.py`).
   Single-line strings count per match; a block spanning lines (e.g. a
   `[[bin]]` name fragment) counts whole-block occurrences. Strings listed
   in both the base and head docs must count equally; added or removed
   entries are reported for reviewer attention but do not fail;
3. (only when the PR body contains `rename-phase: code`) the PR's non-lock,
   non-tooling diff differs from `tools/rename/rename.py --phase code`
   output. Extra flags for that run come from a `rename-flags:` body line
   (only `--compat-aliases` is accepted);
4. a file under `.github/workflows/` (other than this guard's own workflow)
   is added, deleted, or renamed, or its job-ID set changes.

Workflow file *contents* may otherwise change (P4 updates `cargo -p` /
`pnpm --filter` uses in CI in the same PR); names and job IDs may not (G2).

Usage (run with `python3 -I`):

    guard.py --repo ROOT --base SHA --head SHA [--pr-body-file FILE]
             [--frozen-doc PATH ...] [--tool-dir DIR]

`--frozen-doc` pins the list for both sides and may be repeated: the lists
are combined (private-pi-dash reads the OSS file plus its own file of
private-only rows); without it, base and head docs are compared for
evolution.
`--tool-dir` pins the rename tool for check 3 (private runs the OSS tool).
"""

import argparse
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rename  # noqa: E402

GUARD_WORKFLOW = ".github/workflows/rename-guard.yml"
LOCK_NAMES = ("Cargo.lock", "pnpm-lock.yaml")
TOOLING_PREFIXES = ("tools/rename/", "docs/rename/", ".github/")

MIGRATION_RES = (
    re.compile(r"(^|/)rust-api/crates/migration/"),
    re.compile(r"(^|/)rust-cloud/crates/cloud-migration/"),
    re.compile(r"(^|/)migrations/"),
)

JOB_ID_RE = re.compile(r"^  ([A-Za-z0-9_-]+):\s*(#.*)?$")


def fail(message):
    print(f"rename-guard: error: {message}", file=sys.stderr)
    raise SystemExit(2)


def git(repo, *args):
    proc = subprocess.run(
        ["git", "-C", str(repo)] + list(args),
        stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if proc.returncode != 0:
        fail(f"git {' '.join(args)} failed: "
             f"{proc.stderr.decode('utf-8', 'replace').strip()}")
    return proc.stdout


def changed_files(repo, base, head):
    """[(status, path, new_path)] from a three-dot name-status diff."""
    out = git(repo, "diff", "--name-status", "-z", "-M",
              f"{base}...{head}").decode("utf-8", "replace")
    parts = out.split("\0")
    entries = []
    i = 0
    while i < len(parts):
        if not parts[i]:
            i += 1
            continue
        status = parts[i]
        if status.startswith("R"):
            entries.append((status, parts[i + 1], parts[i + 2]))
            i += 3
        else:
            entries.append((status, parts[i + 1], None))
            i += 2
    return entries


def is_migration(path):
    return any(rx.search(path) for rx in MIGRATION_RES)


def check_migrations(entries, allow_cargo_toml=False):
    bad = [(s, p) for s, p, _ in entries
           if s[0] in "ACMRTU" and is_migration(p)
           and not (allow_cargo_toml
                    and p.rsplit("/", 1)[-1] == "Cargo.toml")]
    return [f"migration file {s} {p}" for s, p in bad]


def count_block(repo, rev, block):
    """Whole-block occurrences of a multi-line frozen string at rev.

    git grep splits an embedded newline into OR patterns, so a spanning
    block (e.g. `[[bin]]` + its `name =` line) cannot be counted that way.
    Instead list the candidate files holding the first line, then count the
    block in each blob in Python.
    """
    first = block.split("\n", 1)[0]
    proc = subprocess.run(
        ["git", "-C", str(repo), "grep", "-l", "-F", "-I",
         "-e", first, rev, "--"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if proc.returncode not in (0, 1):
        fail(f"git grep failed: "
             f"{proc.stderr.decode('utf-8', 'replace').strip()}")
    needle = block.encode("utf-8")
    total = 0
    prefix = f"{rev}:"
    for line in proc.stdout.decode("utf-8", "replace").splitlines():
        # `-l` on a rev prints `<rev>:<path>`; the path itself may hold
        # colons, so strip the known rev prefix only.
        path = line[len(prefix):] if line.startswith(prefix) else line
        blob = show_blob(repo, rev, path)
        if blob is None:
            continue
        total += blob.count(needle)
    return total


def count_occurrences(repo, rev, exact, patterns):
    """Total substring/regex matches per string in the tracked tree at rev."""
    counts = {}
    single = [s for s in exact if "\n" not in s]
    if single:
        args = ["grep", "-o", "-F", "-I"]
        for s in single:
            args += ["-e", s]
        args += [rev, "--"]
        try:
            proc = subprocess.run(
                ["git", "-C", str(repo)] + args,
                stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        except OSError as e:
            fail(f"git grep failed: {e}")
        if proc.returncode not in (0, 1):
            fail(f"git grep failed: "
                 f"{proc.stderr.decode('utf-8', 'replace').strip()}")
        for line in proc.stdout.decode("utf-8", "replace").splitlines():
            # -o prints `<rev>:<path>:<match>`; the match itself may contain
            # colons, so split off the first two fields only.
            _, _, match = line.split(":", 2)
            counts[match] = counts.get(match, 0) + 1
    for block in exact:
        if "\n" in block:
            counts[block] = count_block(repo, rev, block)
    for pat in patterns:
        proc = subprocess.run(
            ["git", "-C", str(repo), "grep", "-o", "-E", "-I",
             "-e", pat, rev, "--"],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        if proc.returncode not in (0, 1):
            fail(f"git grep -E failed: "
                 f"{proc.stderr.decode('utf-8', 'replace').strip()}")
        n = len(proc.stdout.decode("utf-8", "replace").splitlines())
        counts[f"re:{pat}"] = n
    return counts


def check_frozen_counts(repo, base, head, base_doc_text, head_doc_text):
    base_exact, base_res = rename.parse_frozen_doc(base_doc_text)
    head_exact, head_res = rename.parse_frozen_doc(head_doc_text)
    common_exact = [s for s in base_exact if s in set(head_exact)]
    common_res = [p for p in base_res if p in set(head_res)]
    notices = []
    for s in base_exact:
        if s not in set(head_exact):
            notices.append(f"frozen entry removed in this PR: {s!r}")
    for s in head_exact:
        if s not in set(base_exact):
            notices.append(f"frozen entry added in this PR: {s!r}")
    base_counts = count_occurrences(repo, base, common_exact, common_res)
    head_counts = count_occurrences(repo, head, common_exact, common_res)
    failures = []
    keys = (["re:" + p for p in common_res]
            + [s for s in common_exact])
    for key in keys:
        before = base_counts.get(key, 0)
        after = head_counts.get(key, 0)
        if before != after:
            failures.append(f"frozen {key!r}: {before} in base, {after} in head")
    return failures, notices


def parse_job_ids(text):
    """Top-level job IDs under `jobs:`. None when the file has no jobs map."""
    in_jobs = False
    ids = set()
    seen_jobs = False
    for line in text.splitlines():
        if re.match(r"^jobs:\s*(#.*)?$", line):
            in_jobs = True
            seen_jobs = True
            continue
        if in_jobs:
            if line.strip() == "" or line.startswith("#"):
                continue
            if line.startswith(" ") is False:
                break
            m = JOB_ID_RE.match(line)
            if m:
                ids.add(m.group(1))
    if not seen_jobs:
        return None
    return ids


def blob_text(repo, rev, path):
    proc = subprocess.run(
        ["git", "-C", str(repo), "show", f"{rev}:{path}"],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    if proc.returncode != 0:
        return None
    try:
        return proc.stdout.decode("utf-8")
    except UnicodeDecodeError:
        return None


def check_workflows(entries, repo, base, head):
    failures = []
    for status, path, new_path in entries:
        if not path.startswith(".github/workflows/"):
            continue
        if path == GUARD_WORKFLOW or (new_path == GUARD_WORKFLOW):
            continue
        if status[0] in "ADR":
            failures.append(f"workflow file {status} {path}"
                            + (f" -> {new_path}" if new_path else "")
                            + " (names are frozen, G2)")
            continue
        if status[0] not in "MT":
            continue
        before = blob_text(repo, base, path)
        after = blob_text(repo, head, new_path or path)
        if before is None or after is None:
            failures.append(f"workflow {path}: cannot read before/after")
            continue
        before_ids = parse_job_ids(before)
        after_ids = parse_job_ids(after)
        if before_ids is None or after_ids is None:
            failures.append(f"workflow {path}: no jobs map found; refusing")
        elif before_ids != after_ids:
            failures.append(
                f"workflow {path}: job IDs changed "
                f"(removed {sorted(before_ids - after_ids)!r}, "
                f"added {sorted(after_ids - before_ids)!r})")
    return failures


def pr_flags(body_file):
    """(is_code_phase, extra_argv) from the PR body markers."""
    if not body_file:
        return False, []
    try:
        body = Path(body_file).read_text(encoding="utf-8")
    except OSError:
        return False, []
    is_code = "rename-phase: code" in body
    extra = []
    for line in body.splitlines():
        if line.strip().startswith("rename-flags:"):
            argv = shlex.split(line.split(":", 1)[1])
            for arg in argv:
                if arg != "--compat-aliases":
                    fail(f"unsupported rename-flags entry {arg!r}")
            extra = argv
    return is_code, extra


def tree_files(repo, rev):
    out = git(repo, "ls-tree", "-r", "--name-only", "-z", rev)
    return [p for p in out.decode("utf-8", "replace").split("\0") if p]


def show_blob(repo, rev, path):
    proc = subprocess.run(
        ["git", "-C", str(repo), "show", f"{rev}:{path}"],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    if proc.returncode != 0:
        return None
    return proc.stdout


RUST_CODE_TOKEN_RE = re.compile(
    r"r#[A-Za-z_]\w*|[A-Za-z_]\w*|\d[\dA-Za-z_.]*"
    r"|::|->|=>|\.\.=|\.\.|==|!=|<=|>=|&&|\|\||<<=|>>=|<<|>>|\+=|-=|\*=|/=|%=|&=|\|=|\^="
    r"|[^\s]"
)


def _tokenize_rust(src):
    """Tokenize Rust source into `(kind, value)` tokens ignoring whitespace."""
    tokens = []
    for kind, start, end in rename.lex_rust(src):
        seg = src[start:end]
        if kind == "comment":
            norm = "\n".join(line.strip() for line in seg.splitlines())
            tokens.append(("comment", norm))
        elif kind == "string":
            tokens.append(("string", seg))
        else:
            for m in RUST_CODE_TOKEN_RE.finditer(seg):
                tokens.append(("code", m.group(0)))
    return tokens


def _expand_use_tree(toks, i, prefix):
    """Expand a Rust `use` tree starting at `toks[i]` into canonical path
    strings; returns `(paths, next_index)` or `(None, i)` if malformed."""
    segs = list(prefix)
    n = len(toks)
    while i < n:
        kind, val = toks[i]
        if kind != "code":
            return None, i
        if val == "{":
            i += 1
            paths = []
            while i < n and not (toks[i] == ("code", "}")):
                sub, i = _expand_use_tree(toks, i, segs)
                if sub is None:
                    return None, i
                paths.extend(sub)
                if i < n and toks[i] == ("code", ","):
                    i += 1
            if i >= n or toks[i] != ("code", "}"):
                return None, i
            return paths, i + 1
        if val == "::":
            if not segs:
                segs.append("")
            i += 1
            continue
        if val in (",", "}", ";"):
            break
        if val == "as":
            if i + 1 >= n or toks[i + 1][0] != "code":
                return None, i
            alias = toks[i + 1][1]
            i += 2
            path = "::".join(segs)
            return [f"{path} as {alias}"], i
        segs.append(val)
        i += 1
    if not segs:
        return [], i
    # Canonicalize `foo::self` -> `foo` (same meaning as bare `foo`).
    if len(segs) >= 2 and segs[-1] == "self":
        segs = segs[:-1]
    return ["::".join(segs)], i


def _single_expr_block_end(tokens, open_idx):
    """If `tokens[open_idx]` is `("code", "{")` enclosing a single expression
    (no top-level `;` and no top-level statement keyword like `let`), return
    the index of the matching `}`, else None."""
    depth = 0
    for k in range(open_idx, len(tokens)):
        tok = tokens[k]
        if tok == ("code", "{"):
            depth += 1
        elif tok == ("code", "}"):
            depth -= 1
            if depth == 0:
                return k
        elif depth == 1 and tok in (("code", ";"), ("code", "let")):
            return None
    return None


def _canonical_rust_stream(src):
    """Canonical token stream invariant under `cargo fmt`.

    Preserves every comment, string literal, and non-`use` code token in
    exact order (ignoring only optional trailing commas before `)`/`]`/`}`/`>`
    and rustfmt's single-expression `{ expr }` wrapping after `=>` or a
    closure `|`), and normalizes contiguous plain `use ...;` blocks (and
    brace groups inside `use` statements) into sorted canonical path lists.
    """
    raw = _tokenize_rust(src)
    # Unwrap rustfmt's single-expression `{ expr }` blocks after `=>` / `|`,
    # drop match-arm-ending commas (rustfmt omits the comma when wrapping an
    # arm body in `{ ... }`), and drop optional trailing commas before closing
    # delimiters `)` / `]` / `}` / `>`.
    tokens = []
    skip_indices = set()
    # Stack of active `=>` arms; each entry records the nesting depth at `=>`.
    depth = 0
    arm_depths = []
    for idx, tok in enumerate(raw):
        if idx in skip_indices:
            continue
        if (tok == ("code", "{")
                and tokens
                and tokens[-1] in (("code", "=>"), ("code", "|"))):
            close_idx = _single_expr_block_end(raw, idx)
            if close_idx is not None:
                skip_indices.add(close_idx)
                if tokens[-1] == ("code", "=>"):
                    if (close_idx + 1 < len(raw)
                            and raw[close_idx + 1] == ("code", ",")):
                        skip_indices.add(close_idx + 1)
                    if arm_depths and arm_depths[-1] == depth:
                        arm_depths.pop()
                continue
        if tok == ("code", ","):
            if arm_depths and arm_depths[-1] == depth:
                arm_depths.pop()
                continue
            j = idx + 1
            while j < len(raw) and (j in skip_indices or raw[j][0] == "comment"):
                j += 1
            if j < len(raw) and raw[j] in (
                ("code", ")"), ("code", "]"), ("code", "}"), ("code", ">")
            ):
                continue
        if tok in (("code", "("), ("code", "["), ("code", "{")):
            depth += 1
        elif tok in (("code", ")"), ("code", "]"), ("code", "}")):
            while arm_depths and arm_depths[-1] >= depth:
                arm_depths.pop()
            depth = max(0, depth - 1)
            # An arm whose body was a non-single-expr block `{ ... }` ends at `}`
            # (with an optional comma after `}`).
            if tok == ("code", "}") and arm_depths and arm_depths[-1] == depth:
                arm_depths.pop()
                if idx + 1 < len(raw) and raw[idx + 1] == ("code", ","):
                    skip_indices.add(idx + 1)
        elif tok == ("code", "=>"):
            arm_depths.append(depth)
        tokens.append(tok)

    out = []
    i = 0
    n = len(tokens)
    while i < n:
        # Match a contiguous run of simple `use ...;` statements (not
        # preceded by `pub`/`crate` visibility or an attribute `#[...]` —
        # handled separately as single `use` trees so visibility and
        # attributes are never dropped or reordered across sibling items).
        if (tokens[i] == ("code", "use")
                and (not out or out[-1] not in (
                    ("code", "pub"), ("code", ")"), ("code", "]")))):
            block_paths = []
            j = i
            while j < n and tokens[j] == ("code", "use"):
                paths, nxt = _expand_use_tree(tokens, j + 1, [])
                if paths is None or nxt >= n or tokens[nxt] != ("code", ";"):
                    break
                block_paths.extend(paths)
                j = nxt + 1
            if j > i:
                out.append(("use_block", tuple(sorted(block_paths))))
                i = j
                continue
        # Single `pub use ...;` (or `pub(...) use ...;`): canonicalize its
        # brace tree without reordering across sibling items.
        if tokens[i] == ("code", "use"):
            paths, nxt = _expand_use_tree(tokens, i + 1, [])
            if paths is not None and nxt < n and tokens[nxt] == ("code", ";"):
                out.append(("use_stmt", tuple(sorted(paths))))
                i = nxt + 1
                continue
        out.append(tokens[i])
        i += 1
    return out


def rustfmt_equivalent(want_bytes, actual_bytes):
    """True iff two Rust source files differ only by `cargo fmt` formatting."""
    if want_bytes == actual_bytes:
        return True
    try:
        want_src = want_bytes.decode("utf-8")
        actual_src = actual_bytes.decode("utf-8")
    except UnicodeDecodeError:
        return False
    return _canonical_rust_stream(want_src) == _canonical_rust_stream(actual_src)


def check_code_output(repo, base, head, tool_dir, extra_argv):
    """Re-run --phase code on the base tree; the PR must match it (plus locks)."""
    tmp = Path(tempfile.mkdtemp(prefix="rename-guard-"))
    try:
        archive = git(repo, "archive", base)
        proc = subprocess.run(["tar", "-x", "-C", str(tmp)],
                              input=archive)
        if proc.returncode != 0:
            fail("could not materialize base tree")
        # The PR's own tool and map (they may evolve in the same PR).
        for name in ("rename.py", "code-map.toml"):
            src = Path(tool_dir) / name
            if src.exists():
                dest = tmp / "tools" / "rename" / name
                dest.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(src, dest)
        cmd = [sys.executable, "-I", str(tmp / "tools" / "rename" / "rename.py"),
               "--phase", "code", "--root", str(tmp)] + extra_argv
        proc = subprocess.run(cmd, stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT)
        if proc.returncode != 0:
            return [f"--phase code failed to run on base: "
                    f"{proc.stdout.decode('utf-8', 'replace')[:2000]}"]
        expected = {}
        for dirpath, _, filenames in os.walk(tmp):
            for name in filenames:
                full = Path(dirpath) / name
                expected[full.relative_to(tmp).as_posix()] = full.read_bytes()
        failures = []
        for path in tree_files(repo, head):
            if path.rsplit("/", 1)[-1] in LOCK_NAMES:
                continue
            if any(path == t or path.startswith(t) for t in TOOLING_PREFIXES):
                continue
            actual = show_blob(repo, head, path)
            want = expected.pop(path, None)
            if want is None:
                failures.append(f"PR adds {path} (not tool output)")
            elif actual != want:
                if (path.endswith(".rs") and actual is not None
                        and rustfmt_equivalent(want, actual)):
                    continue
                failures.append(f"PR changes {path} beyond tool output")
        for path in sorted(expected):
            if path.rsplit("/", 1)[-1] in LOCK_NAMES:
                continue
            if any(path == t or path.startswith(t) for t in TOOLING_PREFIXES):
                continue
            failures.append(f"PR deletes {path} (tool output keeps it)")
        return failures
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def main(argv=None):
    parser = argparse.ArgumentParser(description="rename-guard CI check")
    parser.add_argument("--repo", default=".")
    parser.add_argument("--base", required=True)
    parser.add_argument("--head", required=True)
    parser.add_argument("--pr-body-file", default=None)
    parser.add_argument("--frozen-doc", action="append", default=None)
    parser.add_argument("--tool-dir", default=None)
    args = parser.parse_args(argv)

    repo = Path(args.repo).resolve()
    entries = changed_files(repo, args.base, args.head)

    failures = []
    # Parsed before the migration check: a `--phase code` PR's Cargo.toml
    # edits under the migration dirs are the tool's own dep-key additions
    # (design §6.1 slot), pinned exactly by check 3 below, so they are
    # exempt from check 1. Any other PR still fails on any migration edit.
    is_code, extra = pr_flags(args.pr_body_file)
    failures += check_migrations(entries, allow_cargo_toml=is_code)

    if args.frozen_doc:
        doc_text = "\n".join(Path(doc).read_text(encoding="utf-8")
                             for doc in args.frozen_doc)
        frozen_failures, notices = check_frozen_counts(
            repo, args.base, args.head, doc_text, doc_text)
    else:
        base_doc = blob_text(repo, args.base, "docs/rename/frozen-identifiers.md")
        head_doc = blob_text(repo, args.head, "docs/rename/frozen-identifiers.md")
        if base_doc is None:
            fail("no frozen baseline in base (docs/rename/frozen-identifiers.md); "
                 "the P1 PR must merge before any PR carries the rename label")
        if head_doc is None:
            fail("frozen list deleted in this PR")
        frozen_failures, notices = check_frozen_counts(
            repo, args.base, args.head, base_doc, head_doc)
    failures += frozen_failures

    failures += check_workflows(entries, repo, args.base, args.head)

    if is_code:
        tool_dir = Path(args.tool_dir) if args.tool_dir else (
            repo / "tools" / "rename")
        failures += check_code_output(repo, args.base, args.head, tool_dir,
                                      extra)

    for notice in notices:
        print(f"rename-guard notice: {notice}")
    if failures:
        print("rename-guard FAILED:")
        for failure in failures:
            print(f"  - {failure}")
        return 1
    print("rename-guard passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
