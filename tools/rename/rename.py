# Copyright (c) 2023-present AI Republic, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
r"""Bulk rename tool for the Pi Dash -> Open Dash rename.

Python 3.9+ stdlib only; run with `python3 -I` (isolated: no env, no cwd
dependence, no user site). Idempotent: re-running over its own output
changes nothing. `--dry-run` changes nothing and prints a per-folder table
plus every distinct rewrite.

    rename.py --phase code [--root DIR] [--dry-run] [--compat-aliases]
    rename.py --phase text --list LIST.toml [--root DIR] [--dry-run]

`--phase code` (P4) rewrites only these slots (design §6.1), using
`code-map.toml` beside this script:

- `Cargo.toml`: `[package] name` for mapped packages, and dependency
  `package =` keys (dependency keys are kept, so `use pidash_db::…` lines
  stay untouched; `[[bin]]` names are never touched).
- `package.json`: `name` and dependency entries (with `--compat-aliases`,
  the old names stay as aliases for the P4a -> P4b window).
- `tsconfig*.json` paths, `vite.config.*` aliases, and
  `import … from "@pidash/…"` specifiers (incl. dynamic `import()` and
  `require()`), plus escaped detector spellings (`/@pidash\/…/`) in sweep
  tests, which twin during the window so both spellings still flag.
- `apps/web_new/allowlist.json` runtime entries (twinned during the window).
- `cargo -p <name>` / `--filter <name>` arguments in CI, Dockerfiles and
  scripts.

Anything else it finds (an old name in any other slot) is reported, not
changed. Lock files are never edited (regenerated per design §6.4).

`--phase text` (P3/P5) applies a reviewed `--list` TOML:

    [[rewrite]]
    files = ["apps/web_new/src/**", "docs/**"]
    old = "Pi Dash"
    new = "Open Dash"

A line is never touched when it contains a frozen string (see
`docs/rename/frozen-identifiers.md`, parsed from its ```frozen blocks),
matches a frozen pattern (```frozen-re blocks), is a copyright header, or
lies in an excluded path (design §3: contract-tests, the frozen frontend
and packages, `release/`, history). Skipped matches are reported.
A list entry whose `new` contains `old` is refused (it could not be
idempotent).
"""

import argparse
import fnmatch
import json
import os
import re
import sys
from pathlib import Path

TOOL_DIR = Path(__file__).resolve().parent
DEFAULT_MAP = TOOL_DIR / "code-map.toml"
DEFAULT_DOC = TOOL_DIR / ".." / ".." / "docs" / "rename" / "frozen-identifiers.md"

COPYRIGHT_RE = re.compile(r"Copyright\s+\(c\)")
FROZEN_OPEN_RE = re.compile(r"^(`{3,})frozen\s*$")
FROZEN_RE_OPEN_RE = re.compile(r"^(`{3,})frozen-re\s*$")

# Design §3: never touched by either phase (repo-relative prefixes).
EXCLUDED_PREFIXES = (
    ".git/",
    "node_modules/",
    "target/",
    "cargo-target",
    ".venv",
    "rust-api/contract-tests/",
    "apps/api/",
    "apps/web/",
    "apps/space/",
    "apps/admin/",
    "apps/live/",
    "release/",
    ".ai_design/",
    "tools/rename/tests/",
)

# Excluded package subtrees (only kit/api-client survive; everything else
# under packages/ is deleted soon). Checked as path components so both
# repos' layouts are covered; matched against repo-relative posix paths.
EXCLUDED_PACKAGE_DIRS = (
    "packages/ui/",
    "packages/propel/",
    "packages/editor/",
    "packages/utils/",
    "packages/services/",
    "packages/types/",
    "packages/constants/",
    "packages/i18n/",
    "packages/hooks/",
    "packages/shared-state/",
    "packages/decorators/",
    "packages/logger/",
    "packages/codemods/",
    "packages/tailwind-config/",
    "packages/typescript-config/",
)

LOCK_FILES = {"Cargo.lock", "pnpm-lock.yaml"}

MIGRATION_PATH_RES = (
    re.compile(r"(^|/)rust-api/crates/migration/"),
    re.compile(r"(^|/)rust-cloud/crates/cloud-migration/"),
    re.compile(r"(^|/)migrations/"),
)


def is_migration_path(rel):
    return any(rx.search(rel) for rx in MIGRATION_PATH_RES)

# Text files the code phase may rewrite `cargo -p` / `--filter` args in.
FLAG_REWRITE_SUFFIXES = (
    ".yml", ".yaml", ".sh", ".ps1", ".bash", ".zsh",
    "Dockerfile", ".dockerfile", "Makefile", "justfile",
    ".mk", ".toml", ".cfg", ".ini",
)

TS_CONFIG_NAMES = ("tsconfig.json",)


def fail(message):
    print(f"rename: error: {message}", file=sys.stderr)
    raise SystemExit(2)


def repo_files(root):
    """Yield repo-relative posix paths of tracked files, else walked files."""
    out = []
    try:
        import subprocess

        proc = subprocess.run(
            ["git", "ls-files", "-z"],
            cwd=str(root),
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            check=False,
        )
        if proc.returncode == 0:
            out = [p for p in proc.stdout.decode("utf-8", "replace").split("\0") if p]
            return [p.replace(os.sep, "/") for p in out]
    except OSError:
        pass
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = [d for d in dirnames if d not in (".git", "node_modules", "target")]
        for name in filenames:
            full = Path(dirpath) / name
            out.append(full.relative_to(root).as_posix())
    return sorted(out)


def is_excluded(rel):
    if rel.startswith(EXCLUDED_PREFIXES):
        return True
    if "/packages/" in rel or rel.startswith("packages/"):
        for prefix in EXCLUDED_PACKAGE_DIRS:
            if rel.startswith(prefix) or f"/{prefix}" in rel:
                return True
    return False


def read_text(path):
    try:
        with open(path, "r", encoding="utf-8", newline="") as f:
            return f.read()
    except (UnicodeDecodeError, OSError):
        return None


def write_text(path, text):
    with open(path, "w", encoding="utf-8", newline="") as f:
        f.write(text)


def split_kept(text):
    return text.splitlines(keepends=True)


def split_line(line):
    if line.endswith("\r\n"):
        return line[:-2], "\r\n"
    if line.endswith("\n") or line.endswith("\r"):
        return line[:-1], line[-1]
    return line, ""


# ---------------------------------------------------------------------------
# Frozen list (parsed from the doc; single source of truth)
# ---------------------------------------------------------------------------

def parse_frozen_doc(text):
    """Return (exact_strings, pattern_strings) from fenced blocks.

    Order-preserving deduplication: one string may be frozen under several
    rows (different owners, e.g. `pidash-cloud` as a user agent and as a
    prod binary); it still counts once."""
    exact, patterns = [], []
    fence = None
    kind = None
    buf = []
    for raw in text.splitlines():
        line = raw.strip()
        if fence is None:
            m = FROZEN_OPEN_RE.match(line)
            if m:
                fence, kind, buf = m.group(1), "exact", []
                continue
            m = FROZEN_RE_OPEN_RE.match(line)
            if m:
                fence, kind, buf = m.group(1), "re", []
                continue
        else:
            if line.startswith(fence) and set(line) == {"`"}:
                # One block is one string (lines joined); multi-name rows use
                # one single-line block per string so each counts separately.
                # Empty blocks parse as nothing.
                joined = "\n".join(buf)
                if joined:
                    (exact if kind == "exact" else patterns).append(joined)
                fence = None
                continue
            buf.append(raw.rstrip("\n"))
    if fence is not None:
        fail("unterminated fenced block in frozen-identifiers.md")
    return list(dict.fromkeys(exact)), list(dict.fromkeys(patterns))


def load_frozen(doc_path):
    text = read_text(doc_path)
    if text is None:
        fail(f"cannot read frozen list {doc_path}")
    exact, patterns = parse_frozen_doc(text)
    if not exact:
        fail(f"no frozen strings parsed from {doc_path}")
    compiled = []
    for pat in patterns:
        try:
            compiled.append(re.compile(pat))
        except re.error as e:
            fail(f"bad frozen-re pattern {pat!r}: {e}")
    return exact, compiled


# ---------------------------------------------------------------------------
# Code map
# ---------------------------------------------------------------------------

def load_code_map(path):
    data = _load_code_map_raw(path)
    cargo = dict(data.get("cargo", {}))
    npm = dict(data.get("npm", {}))
    compat = bool(data.get("compat_aliases", {}).get("enabled", False))
    if not cargo and not npm:
        fail(f"no rename map in {path}")
    return cargo, npm, compat


def load_crate_imports(path):
    """Load the optional `[crate_imports]` table (`old_lib` -> `new_lib`)."""
    data = _load_code_map_raw(path)
    return dict(data.get("crate_imports", {}))


def _load_code_map_raw(path):
    try:
        import tomllib
    except ImportError:
        tomllib = None
    if tomllib is not None:
        with open(path, "rb") as f:
            return tomllib.load(f)
    return _toml_minimal(read_text(path) or "")


def _toml_minimal(text):
    """Section/key parser for the flat code-map shape (pre-3.11 fallback)."""
    data, section = {}, None
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("[") and line.endswith("]"):
            section = line[1:-1].strip()
            data.setdefault(section, {})
            continue
        m = re.match(r'^"((?:[^"\\]|\\.)*)"\s*=\s*(.+)$', line)
        if not m or section is None:
            continue
        key = m.group(1)
        val = m.group(2).strip()
        if val == "true":
            data[section][key] = True
        elif val == "false":
            data[section][key] = False
        else:
            vm = re.match(r'^"((?:[^"\\]|\\.)*)"$', val)
            if vm:
                data[section][key] = vm.group(1)
    return data


# ---------------------------------------------------------------------------
# --phase code
# ---------------------------------------------------------------------------

class CodeEdit:
    def __init__(self):
        self.rewrites = []  # (old, new)
        self.reports = []  # (rel, lineno, detail)
        self.files_changed = set()
        self.folders = {}

    def record(self, rel, old, new, count=1):
        self.rewrites.append((old, new, count))
        self.files_changed.add(rel)
        folder = rel.rsplit("/", 1)[0] if "/" in rel else "."
        self.folders[folder] = self.folders.get(folder, 0) + count

    def report(self, rel, lineno, detail):
        self.reports.append((rel, lineno, detail))


TOML_DEPS_SECTIONS = ("dependencies", "dev-dependencies", "build-dependencies")


def toml_section_kind(header):
    """Classify a `[…]` header for Cargo.toml slot detection."""
    name = header.strip().strip("[]").strip()
    if name == "package":
        return "package"
    if name in ("workspace.dependencies", "workspace"):
        return "workspace"
    parts = name.split(".")
    if parts[-1] in TOML_DEPS_SECTIONS or (
        len(parts) >= 2 and parts[-2] in TOML_DEPS_SECTIONS
    ):
        return "deps"
    if len(parts) >= 2 and parts[-2] == "dependencies" and parts[-1] not in (
        "dependencies",
    ):
        # `[dependencies.foo]` style is handled separately.
        return "deps-table"
    return None


def _strip_package_key(inline_table, expected_pkg):
    """Remove redundant `package = "<expected_pkg>"` from an inline TOML table."""
    pat = re.compile(
        r',\s*package\s*=\s*"' + re.escape(expected_pkg) + r'"'
        r'|package\s*=\s*"' + re.escape(expected_pkg) + r'"\s*,\s*'
        r'|\s*package\s*=\s*"' + re.escape(expected_pkg) + r'"\s*'
    )
    return pat.sub("", inline_table)


def _strip_lib_pins(lines, crate_imports, rel, edit):
    """Remove `[lib]` pin `name = "<old_lib>"` for mapped crate imports."""
    out = []
    i = 0
    changed = False
    while i < len(lines):
        body, _ = split_line(lines[i])
        stripped = body.strip()
        if stripped == "[lib]":
            # Gather lines belonging to this `[lib]` section up to the next header.
            j = i + 1
            while j < len(lines):
                b, _ = split_line(lines[j])
                s = b.strip()
                if s.startswith("[") and s.rstrip().endswith("]"):
                    break
                j += 1
            sec = lines[i + 1 : j]
            kept = []
            removed_old = None
            has_other_kv = False
            for ln in sec:
                lb, _ = split_line(ln)
                ls = lb.strip()
                m = re.match(r'^name\s*=\s*"([^"]+)"\s*(?:#.*)?$', ls)
                if m and m.group(1) in crate_imports:
                    removed_old = m.group(1)
                    continue
                if ls and not ls.startswith("#"):
                    has_other_kv = True
                kept.append(ln)
            if removed_old is not None:
                edit.record(rel, f'[lib] name = "{removed_old}"',
                            "(default lib name)")
                changed = True
                if has_other_kv:
                    out.append(lines[i])
                    out.extend(kept)
                else:
                    # Drop the empty `[lib]` block and collapse any double blank
                    # line left behind.
                    if (out and split_line(out[-1])[0].strip() == ""
                            and j < len(lines)):
                        # Keep the single blank line already in `out` before the
                        # next section header.
                        pass
                i = j
                continue
        out.append(lines[i])
        i += 1
    return out, changed


def workspace_migration_inherited_deps(root, cargo_rel, dep_key_map):
    """Return old dependency keys inherited with `workspace = true` by any
    untouched migration crate in the same Cargo workspace."""
    if not dep_key_map:
        return set()
    ws_dir = (root / cargo_rel).parent
    ws_text = read_text(root / cargo_rel)
    if not ws_text or "[workspace]" not in ws_text:
        return set()
    inherited = set()
    for m in re.finditer(r'"([^"]+)"', ws_text):
        member = m.group(1)
        member_cargo = (ws_dir / member / "Cargo.toml").resolve()
        try:
            member_rel = member_cargo.relative_to(root).as_posix()
        except ValueError:
            continue
        if not is_migration_path(member_rel) or not member_cargo.is_file():
            continue
        mtext = read_text(member_cargo)
        if not mtext:
            continue
        for old_pkg in dep_key_map:
            if re.search(
                r'^\s*' + re.escape(old_pkg)
                + r'\s*=\s*\{[^}]*\bworkspace\s*=\s*true\b',
                mtext,
                re.MULTILINE,
            ):
                inherited.add(old_pkg)
    return inherited


def rewrite_cargo(text, cargo_map, rel, edit, has_lib=False,
                  crate_imports=None, keep_workspace_aliases=()):
    """Rewrite `[package] name`, dependency `package =` keys, and
    `[profile.*.package.<name>]` override headers (they name a package, so
    the rename must follow them or the override silently stops matching).

    When `crate_imports` is empty (P4 mode): renaming a `[package] name`
    with a library target pins `[lib] name` to the old crate name and keeps
    dependency keys old, so `use pidash_*::` paths stay untouched.

    When `crate_imports` is populated (crate-import rename mode): removes
    `[lib] name = "<old_lib>"` pins, renames dependency keys from `<old_pkg>`
    to `<new_pkg>`, and drops redundant `package = "<new_pkg>"` attributes.
    Keys listed in `keep_workspace_aliases` keep their old entry alongside
    the new entry in `[workspace.dependencies]` so untouched migration crates
    inheriting `{ workspace = true }` keep compiling.
    """
    crate_imports = crate_imports or {}
    dep_key_map = {
        old.replace("_", "-"): new.replace("_", "-")
        for old, new in crate_imports.items()
    }
    keep_ws = set(keep_workspace_aliases)
    lines = split_kept(text)
    changed = False
    if crate_imports:
        lines, lib_changed = _strip_lib_pins(lines, crate_imports, rel, edit)
        changed |= lib_changed
    # Pre-scan [workspace.dependencies] keys so keeping a workspace alias is
    # idempotent on re-runs.
    existing_ws_keys = set()
    cur_sec = None
    for ln in lines:
        b, _ = split_line(ln)
        s = b.strip()
        if s.startswith("[") and s.rstrip().endswith("]"):
            cur_sec = s
            continue
        if cur_sec == "[workspace.dependencies]":
            km = re.match(r"^\s*([A-Za-z0-9_.-]+)\s*=", b)
            if km:
                existing_ws_keys.add(km.group(1))
    out = []
    section = None
    i = 0
    renamed_old = None
    package_header_idx = None
    seen_lib_header = False
    # Multiline `[dependencies.foo]` tables: collect, then insert/strip package key.
    pending_table = None  # (old_name, header_index, renamed_key)
    pending_has_package = False
    pending_buf = []
    crate_comment_re = (
        re.compile(
            r"\b("
            + "|".join(re.escape(k) for k in sorted(crate_imports, key=len, reverse=True))
            + r")(?=::)"
        )
        if crate_imports else None
    )
    while i < len(lines):
        body, ending = split_line(lines[i])
        stripped = body.strip()
        if stripped.startswith("#") and crate_comment_re is not None:
            def _csub(cm):
                old_c = cm.group(1)
                new_c = crate_imports[old_c]
                edit.record(rel, old_c + "::", new_c + "::")
                return new_c
            new_body, n = crate_comment_re.subn(_csub, body)
            if n:
                out.append(new_body + ending)
                changed = True
                i += 1
                continue
        if stripped.startswith("[") and stripped.rstrip().endswith("]"):
            if pending_table is not None:
                changed |= flush_deps_table(out, edit, rel, cargo_map,
                                            pending_table,
                                            pending_has_package, pending_buf)
                pending_table, pending_buf = None, []
                pending_has_package = False
            prof = re.match(
                r"^(\s*\[\s*(?:workspace\.)?profile\.\S+\.package\.)"
                r"([\"']?)([A-Za-z0-9_.-]+)\2(\s*\]\s*)$", stripped)
            if prof and prof.group(3) in cargo_map:
                old, new = prof.group(3), cargo_map[prof.group(3)]
                edit.record(rel, old, new)
                new_header = (f"{prof.group(1)}{prof.group(2)}{new}"
                              f"{prof.group(2)}{prof.group(4)}")
                out.append(new_header + ending)
                section = new_header
                changed = True
                i += 1
                continue
            section = stripped
            if re.match(r"^\[\s*lib(\s|\.|])", stripped):
                seen_lib_header = True
            if stripped == "[package]" and package_header_idx is None:
                package_header_idx = len(out)
            kind = toml_section_kind(stripped)
            parts = stripped.strip("[]").strip().split(".")
            if kind == "deps-table" or (
                len(parts) >= 2 and parts[-2] == "dependencies"
            ):
                dep = parts[-1].strip().strip("\"'")
                if dep in dep_key_map:
                    new_dep = dep_key_map[dep]
                    new_header = re.sub(
                        r"(\.\s*[\"']?)" + re.escape(dep) + r"([\"']?\s*\])$",
                        lambda m: m.group(1) + new_dep + m.group(2),
                        body,
                    )
                    edit.record(rel, dep, new_dep)
                    changed = True
                    pending_table = (dep, len(out), True)
                    pending_has_package = False
                    pending_buf = []
                    out.append(new_header + ending)
                    i += 1
                    continue
                if dep in cargo_map:
                    pending_table = (dep, len(out), False)
                    pending_has_package = False
                    pending_buf = []
                    out.append(lines[i])
                    i += 1
                    continue
            out.append(lines[i])
            i += 1
            continue
        if pending_table is not None:
            if pending_table[2]:
                # Drop redundant `package = "<new>"` inside a renamed table.
                new_pkg = dep_key_map[pending_table[0]]
                if re.match(r'^\s*package\s*=\s*"' + re.escape(new_pkg) + r'"\s*$', body):
                    changed = True
                    i += 1
                    if i < len(lines) and split_line(lines[i])[0].strip().startswith("["):
                        out.extend(pending_buf)
                        pending_table, pending_buf = None, []
                        pending_has_package = False
                    continue
            if re.match(r'^\s*package\s*=', body):
                pending_has_package = True
            pending_buf.append(lines[i])
            i += 1
            if stripped in ("",) or (i < len(lines) and split_line(lines[i])[0].strip().startswith("[")):
                changed |= flush_deps_table(out, edit, rel, cargo_map,
                                            pending_table,
                                            pending_has_package, pending_buf)
                pending_table, pending_buf = None, []
                pending_has_package = False
            continue
        kind = toml_section_kind(section or "")
        if kind == "package":
            m = re.match(r'^(\s*name\s*=\s*")([^"]*)(".*)$', body)
            if m and m.group(2) in cargo_map:
                new = cargo_map[m.group(2)]
                edit.record(rel, m.group(2), new)
                out.append(f"{m.group(1)}{new}{m.group(3)}{ending}")
                changed = True
                if renamed_old is None:
                    renamed_old = m.group(2)
                i += 1
                continue
        if kind in ("deps", "workspace"):
            m = re.match(r"^(\s*)([A-Za-z0-9_.-]+)(\s*=\s*)(.*)$", body)
            if m and m.group(2) in dep_key_map:
                old, new = m.group(2), dep_key_map[m.group(2)]
                rest = m.group(4)
                if kind == "workspace" and old in keep_ws:
                    if new in existing_ws_keys:
                        out.append(lines[i])
                        i += 1
                        continue
                    cleaned = _strip_package_key(rest, new)
                    edit.record(rel, old, new)
                    out.append(f"{m.group(1)}{new}{m.group(3)}{cleaned}{ending}")
                    out.append(
                        f"{m.group(1)}# Kept for migration crate(s) "
                        f"(migration files are not edited by rename PRs).{ending}"
                    )
                    out.append(lines[i])
                    existing_ws_keys.add(new)
                    changed = True
                    i += 1
                    continue
                if rest.startswith("{") and rest.rstrip().endswith("}"):
                    cleaned = _strip_package_key(rest, new)
                    edit.record(rel, old, new)
                    out.append(f"{m.group(1)}{new}{m.group(3)}{cleaned}{ending}")
                    changed = True
                    i += 1
                    continue
                if rest.startswith("{"):
                    buf = [lines[i]]
                    j = i + 1
                    depth = rest.count("{") - rest.count("}")
                    while j < len(lines) and depth > 0:
                        b, _ = split_line(lines[j])
                        depth += b.count("{") - b.count("}")
                        buf.append(lines[j])
                        j += 1
                    joined = "".join(buf)
                    renamed_joined = (
                        f"{m.group(1)}{new}{m.group(3)}"
                        + _strip_package_key(joined[m.start(4):], new)
                    )
                    edit.record(rel, old, new)
                    out.append(renamed_joined)
                    changed = True
                    i = j
                    continue
                out.append(f"{m.group(1)}{new}{m.group(3)}{rest}{ending}")
                edit.record(rel, old, new)
                changed = True
                i += 1
                continue
            if m and m.group(2) in cargo_map:
                old, new = m.group(2), cargo_map[m.group(2)]
                rest = m.group(4)
                if re.search(r"\bworkspace\s*=\s*true\b", rest):
                    # Inherited from [workspace.dependencies], which carries
                    # the `package =` key; Cargo rejects it on the member.
                    out.append(lines[i])
                    i += 1
                    continue
                if rest.startswith("{") and rest.rstrip().endswith("}"):
                    pm = re.search(r'package\s*=\s*"([^"]*)"', rest)
                    if pm:
                        if pm.group(1) != new:
                            edit.report(rel, i + 1,
                                        f"dependency {old} has package "
                                        f"{pm.group(1)!r}, expected {new!r}; left alone")
                        out.append(lines[i])
                    else:
                        inner = rest.rstrip()
                        assert inner.endswith("}")
                        content = inner[1:-1].strip()
                        if content:
                            rebuilt = "{ " + content + f", package = \"{new}\" }}"
                        else:
                            rebuilt = "{ " + f"package = \"{new}\"" + " }"
                        trailing = rest[len(rest.rstrip()):]
                        edit.record(rel, old, new)
                        out.append(f"{m.group(1)}{old}{m.group(3)}{rebuilt}{trailing}{ending}")
                        changed = True
                    i += 1
                    continue
                if rest.startswith("{"):
                    # Multiline inline table: accumulate to the closing brace.
                    buf = [lines[i]]
                    j = i + 1
                    depth = rest.count("{") - rest.count("}")
                    while j < len(lines) and depth > 0:
                        b, _ = split_line(lines[j])
                        depth += b.count("{") - b.count("}")
                        buf.append(lines[j])
                        j += 1
                    joined = "".join(split_line(b)[0] for b in buf)
                    pm = re.search(r'package\s*=\s*"([^"]*)"', joined)
                    if pm:
                        if pm.group(1) != new:
                            edit.report(rel, i + 1,
                                        f"dependency {old} has package "
                                        f"{pm.group(1)!r}, expected {new!r}; left alone")
                        out.extend(buf)
                    else:
                        last_body, last_end = split_line(buf[-1])
                        stripped_last = last_body.rstrip()
                        assert stripped_last.endswith("}")
                        head = stripped_last[:-1].rstrip()
                        sep = ", " if re.search(r"\S", head[head.find("{") + 1:]) else ""
                        buf[-1] = f"{head}{sep}package = \"{new}\"}}" + last_end
                        edit.record(rel, old, new)
                        out.extend(buf)
                        changed = True
                    i = j
                    continue
                # Plain version string or workspace flag: nothing to rewrite.
                out.append(lines[i])
                i += 1
                continue
        out.append(lines[i])
        i += 1
    if pending_table is not None:
        changed |= flush_deps_table(out, edit, rel, cargo_map,
                                    pending_table,
                                    pending_has_package, pending_buf)
    if (renamed_old is not None and has_lib and not seen_lib_header
            and package_header_idx is not None
            and renamed_old not in dep_key_map):
        lib_name = renamed_old.replace("-", "_")
        block = ["[lib]\n", f"name = \"{lib_name}\"\n"]
        insert_at = None
        for idx in range(package_header_idx + 1, len(out)):
            body, _ = split_line(out[idx])
            if body.strip().startswith("[") and body.strip().rstrip().endswith("]"):
                insert_at = idx
                break
        if insert_at is None:
            if out and split_line(out[-1])[0].strip() != "":
                out.append("\n")
            out.extend(block)
        else:
            prev_blank = (insert_at > 0
                          and split_line(out[insert_at - 1])[0].strip() == "")
            new_lines = [] if prev_blank else ["\n"]
            new_lines.extend(block)
            new_lines.append("\n")
            out[insert_at:insert_at] = new_lines
        edit.record(rel, renamed_old, lib_name)
        changed = True
    return ("".join(out), changed)


def flush_deps_table(out, edit, rel, cargo_map, pending, has_package, buf):
    old, _, renamed_key = pending
    if renamed_key:
        out.extend(buf)
        return False
    new = cargo_map.get(old, old)
    if has_package:
        out.extend(buf)
        return False
    if not buf:
        out.append('package = "%s"\n' % new)
    else:
        first_body, first_end = split_line(buf[0])
        out.append(first_body + first_end)
        out.append('package = "%s"\n' % new)
        out.extend(buf[1:])
    if new != old:
        edit.record(rel, old, new)
    return True


def rewrite_package_json(text, npm_map, rel, edit, compat_aliases):
    """Rename `name` and dependency entries; old names stay as aliases iff
    compat_aliases (the P4a window). Text-based so formatting is preserved."""
    found = set()
    try:
        data = json.loads(text)
    except json.JSONDecodeError:
        edit.report(rel, 0, "package.json does not parse; left alone")
        return text, False
    if data.get("name") in npm_map:
        found.add(data["name"])
    for section in ("dependencies", "devDependencies", "peerDependencies",
                    "optionalDependencies"):
        for key in data.get(section, {}):
            if key in npm_map:
                found.add(key)
    if not found:
        return text, False
    lines = split_kept(text)
    out = []
    changed = False
    new_values = set(npm_map.values())
    for index, line in enumerate(lines):
        body, ending = split_line(line)
        # A compat-alias line is output, not input: with aliases on it is
        # kept verbatim; with aliases off (P4b) it is removed, restoring the
        # previous line's comma.
        alias_value = re.search(r':\s*"workspace:([^"]+)@\*"\s*,?\s*$', body)
        if alias_value and alias_value.group(1) in new_values:
            key = re.match(r'\s*"([^"]+)"\s*:', body)
            if compat_aliases:
                out.append(line)
                continue
            edit.record(rel, key.group(1) if key else body.strip(), "(alias removed)")
            if not body.rstrip().endswith(",") and out:
                prev_body, prev_end = split_line(out[-1])
                stripped = prev_body.rstrip()
                if stripped.endswith(","):
                    out[-1] = stripped[:-1] + prev_end
            changed = True
            continue
        replaced = body
        renamed_here = []
        for old in sorted(found, key=len, reverse=True):
            new = npm_map[old]
            # Quoted token only: never touches comments or prose.
            token = re.compile(r'"' + re.escape(old) + r'"')
            if token.search(replaced):
                replaced = token.sub(f'"{new}"', replaced)
                edit.record(rel, old, new)
                changed = True
                if compat_aliases and old != data.get("name"):
                    m = re.search(r'"' + re.escape(new) + r'"\s*:\s*"([^"]*)"',
                                  replaced)
                    if m and m.group(1).startswith("workspace:"):
                        renamed_here.append((old, f"workspace:{new}@*"))
        if renamed_here and not replaced.rstrip().endswith(","):
            # Last entry in its object: take the comma so the alias line
            # below stays valid JSON.
            replaced = replaced.rstrip() + ","
            if ending == "":
                ending = "\n"
        out.append(replaced + ending)
        for old_key, alias_spec in renamed_here:
            nxt = next_nonblank(lines, index + 1)
            indent = replaced[:len(replaced) - len(replaced.lstrip())]
            # The alias is the last entry only when the next original line
            # closes the object; otherwise it takes a comma too.
            last = nxt is not None and nxt.lstrip().startswith(("}", "]"))
            comma = "" if last else ","
            out.append(f'{indent}"{old_key}": "{alias_spec}"{comma}{ending}')
            edit.record(rel, old_key, alias_spec)
            changed = True
    return "".join(out), changed


def rewrite_allowlist(text, npm_map, rel, edit, compat_aliases):
    """Twin `@pidash/*` runtime entries in `allowlist.json`.

    `check:deps` reads the string-entry arrays (e.g. `web_new`); during the
    P4a window the renamed packages resolve under both names, so every run
    of mapped entries already in the file gains the new-name twins as one
    sorted block directly before it (same indent). P4b removes the old
    twins. Only plain `"name"` / `"name",` entry lines are twinned: the
    per-package transitive-dependency keys at the bottom of the file keep
    their shape.
    """
    try:
        json.loads(text)
    except json.JSONDecodeError:
        edit.report(rel, 0, "allowlist.json does not parse; left alone")
        return text, False
    scoped = sorted(((o, n) for o, n in npm_map.items() if "/" in o),
                    key=lambda kv: len(kv[0]), reverse=True)
    present = set()
    for old, new in scoped:
        if f'"{old}"' in text and f'"{new}"' in text:
            present.add(old)
    lines = split_kept(text)
    out = []
    changed = False
    pending = []

    def flush():
        nonlocal changed
        if not pending:
            return
        olds = []
        for body, ending in pending:
            for old, new in scoped:
                if (body.strip() in (f'"{old}"', f'"{old}",')
                        and f'"{new}"' not in text):
                    olds.append(old)
                    break
        if olds:
            indent = pending[0][0][:len(pending[0][0])
                                   - len(pending[0][0].lstrip())]
            newline = pending[0][1] if pending[0][1] else "\n"
            for old in sorted(olds, key=lambda o: scoped_dict[o]):
                out.append(f'{indent}"{scoped_dict[old]}",{newline}')
                edit.record(rel, old, scoped_dict[old])
                changed = True
        for body, ending in pending:
            out.append(body + ending)
        pending.clear()

    scoped_dict = dict(scoped)
    for line in lines:
        body, ending = split_line(line)
        stripped = body.strip()
        if not compat_aliases:
            dropped = False
            for old, new in scoped:
                if old in present and stripped in (f'"{old}"',
                                                  f'"{old}",'):
                    edit.record(rel, old, "(twin removed)")
                    changed = True
                    dropped = True
                    if not body.rstrip().endswith(",") and out:
                        prev_body, prev_end = split_line(out[-1])
                        trimmed = prev_body.rstrip()
                        if trimmed.endswith(","):
                            out[-1] = trimmed[:-1] + prev_end
                    break
            if dropped:
                continue
            out.append(line)
            continue
        is_old = any(stripped in (f'"{old}"', f'"{old}",')
                     for old, _ in scoped)
        if is_old:
            pending.append((body, ending))
        else:
            flush()
            out.append(line)
    flush()
    return "".join(out), changed


def next_nonblank(lines, start):
    for i in range(start, len(lines)):
        body, _ = split_line(lines[i])
        if body.strip():
            return body
    return None


def brace_region(text, key):
    """Return (start, end) offsets of the `{…}` object after `"key"`, with
    balanced braces, or None. Used to confine rewrites to tsconfig `paths`
    and Vite `alias` objects.

    Quoted keys (`"paths":`) are tried first; Vite-style configs use a bare
    key (`alias: [...]`), which is accepted as a fallback so a prose mention
    can never shadow the real section."""
    m = re.search(r'"' + re.escape(key) + r'"\s*:', text)
    if not m:
        m = re.search(r'(?<![\w$"\'`-])' + re.escape(key) + r'\s*:', text)
    if not m:
        return None
    i = m.end()
    while i < len(text) and text[i] != "{":
        if text[i] == "[":
            break
        i += 1
    if i >= len(text) or text[i] != "{":
        # Array form (`alias: [...]`): balance brackets instead.
        if i < len(text) and text[i] == "[":
            return bracket_region(text, i)
        return None
    depth = 0
    in_str = None
    start = i
    while i < len(text):
        c = text[i]
        if in_str:
            if c == "\\":
                i += 1
            elif c == in_str:
                in_str = None
        elif c in ("'", '"'):
            in_str = c
        elif c == "{":
            depth += 1
        elif c == "}":
            depth -= 1
            if depth == 0:
                return (start, i + 1)
        i += 1
    return None


def bracket_region(text, start):
    depth = 0
    in_str = None
    i = start
    while i < len(text):
        c = text[i]
        if in_str:
            if c == "\\":
                i += 1
            elif c == in_str:
                in_str = None
        elif c in ("'", '"'):
            in_str = c
        elif c == "[":
            depth += 1
        elif c == "]":
            depth -= 1
            if depth == 0:
                return (start, i + 1)
        i += 1
    return None


def npm_spec_re(npm_map):
    alts = sorted(npm_map, key=len, reverse=True)
    return re.compile(r'"(' + "|".join(re.escape(a) for a in alts) + r')((?:/[^"]*)?)"')


def _scope_pattern(npm_map, escaped):
    r"""Alternation of mapped scopes, longest first. Escaped form matches the
    `@pidash\/name` spelling inside regex literals (`find: /…/`)."""
    alts = sorted(npm_map, key=len, reverse=True)
    if escaped:
        # Only scoped names have an escaped spelling. An unscoped name such
        # as the root package `pi-dash` would otherwise match inside paths
        # and other scopes (`@pi-dash/types`, `vendor/pi-dash/`).
        alts = [a.replace("/", "\\/") for a in alts if "/" in a]
        if not alts:
            return r"(?!)"
        return r"(?<![\w-])(?:" + "|".join(re.escape(a) for a in alts) + ")"
    return "(?:" + "|".join(re.escape(a) for a in alts) + ")"


def to_new_names(span, npm_map):
    """Swap every mapped old scope in `span` (quoted or regex-escaped) to
    its new name."""
    for old in sorted(npm_map, key=len, reverse=True):
        new = npm_map[old]
        span = span.replace(f'"{old}"', f'"{new}"')
        span = span.replace(f'"{old}/', f'"{new}/')
        if "/" in old:
            span = re.sub(re.escape(old.replace("/", "\\/")) + r"(?![\w-])",
                          new.replace("/", "\\/"), span)
    return span


def to_old_names(span, npm_map):
    """Swap every mapped new scope in `span` (quoted or regex-escaped) back
    to its old name."""
    for old in sorted(npm_map, key=len, reverse=True):
        new = npm_map[old]
        span = span.replace(f'"{new}"', f'"{old}"')
        span = span.replace(f'"{new}/', f'"{old}/')
        if "/" in new:
            span = re.sub(re.escape(new.replace("/", "\\/")) + r"(?![\w-])",
                          old.replace("/", "\\/"), span)
    return span


def _line_has_old(line, npm_map):
    return to_new_names(line, npm_map) != line


def _line_has_new(line, npm_map):
    return to_old_names(line, npm_map) != line


def is_region_entry(line, region_key):
    """True when `line` is a single-line entry of the region: a `"key": …`
    line in tsconfig `paths`, a single-line `{ … }` object in a Vite `alias`
    array. Comments and multi-line entries are not entries."""
    body = line.strip()
    if not body or body.startswith("//"):
        return False
    if region_key == "paths":
        return bool(re.match(r'"[^"]*"\s*:', body))
    return bool(re.match(r"\{.*\}\s*,?\s*(//.*)?$", body))


def rewrite_spec_line(line, npm_map, rel, edit):
    """Rewrite quoted and regex-escaped mapped scopes in one region line."""
    pattern = npm_spec_re(npm_map)
    escaped = re.compile(_scope_pattern(npm_map, escaped=True) + r"(?![\w-])")

    def sub(m):
        old, rest = m.group(1), m.group(2)
        new = npm_map[old]
        edit.record(rel, old + rest, new + rest)
        return f'"{new}{rest}"'

    def esub(m):
        old = m.group(0).replace("\\/", "/")
        new = npm_map[old]
        edit.record(rel, old, new)
        return new.replace("/", "\\/")

    line, n1 = pattern.subn(sub, line)
    line, n2 = escaped.subn(esub, line)
    return line, (n1 + n2) > 0


def rewrite_region_lines(lines, npm_map, rel, edit, base_lineno, region_key,
                         compat_aliases):
    """Twin-aware rewrite of one region's lines.

    With compat_aliases (the P4a window) every rewritten entry keeps its old
    name beside the new one, so both resolve; an already-twinned pair is
    left in place, making a re-run a no-op. Without it (P4b) old twins are
    removed. Returns (new_lines, changed).
    """
    paired = set()
    protected = set()
    doomed = set()
    uncomma = set()
    for i in range(len(lines) - 1):
        a, b = lines[i], lines[i + 1]
        if i in paired or (i + 1) in paired:
            continue
        if not (is_region_entry(a, region_key)
                and is_region_entry(b, region_key)):
            continue
        # Twins are equal modulo the name swap and a trailing comma (the
        # new twin of a last entry takes a comma the old twin lacks).
        # to_old_names is the exact inverse on mapped names, so no further
        # comparison can disagree. A hand-diverged old line is not a twin:
        # it is rewritten and twinned on its own, preserving its value.
        def norm(line):
            line = to_new_names(line, npm_map).rstrip()
            return line[:-1] if line.endswith(",") else line
        if a == b or norm(a) != norm(b):
            continue
        a_old = _line_has_old(a, npm_map) and not _line_has_new(a, npm_map)
        b_old = _line_has_old(b, npm_map) and not _line_has_new(b, npm_map)
        a_new = _line_has_new(a, npm_map) and not _line_has_old(a, npm_map)
        b_new = _line_has_new(b, npm_map) and not _line_has_old(b, npm_map)
        if compat_aliases:
            if (a_new and b_old) or (a_old and b_new):
                paired.update((i, i + 1))
                protected.add(i + 1 if (a_new and b_old) else i)
        elif (a_new and b_old) or (a_old and b_new):
            paired.update((i, i + 1))
            gone, kept = (i + 1, i) if (a_new and b_old) else (i, i + 1)
            doomed.add(gone)
            # The P4a twin of a last entry gave the new line a comma the old
            # line lacked; removing the old twin restores the comma state.
            if (not lines[gone].rstrip().endswith(",")
                    and lines[kept].rstrip().endswith(",")):
                uncomma.add(kept)
    out = []
    changed = False
    for i, line in enumerate(lines):
        if i in doomed:
            edit.record(rel, line.strip()[:60], "(alias removed)")
            changed = True
            continue
        if i in uncomma:
            stripped = line.rstrip()
            line = stripped[:-1] + line[len(stripped):]
            changed = True
        if i in protected:
            out.append(line)
            continue
        entry = is_region_entry(line, region_key)
        pure_old = (_line_has_old(line, npm_map)
                    and not _line_has_new(line, npm_map))
        new_line, rewrote = rewrite_spec_line(line, npm_map, rel, edit)
        if rewrote and compat_aliases and "find" in line and not entry:
            edit.report(rel, base_lineno + i + 1,
                        "mapped name in a multi-line entry; not twinned")
        # Unpaired by construction here: a twin next door would have been
        # detected above (both sides are entry lines then), and paired lines
        # never reach this branch rewritten (old members are protected, new
        # members are not pure-old).
        if compat_aliases and rewrote and entry and pure_old:
            if not new_line.rstrip().endswith(","):
                new_line = new_line.rstrip() + ","
            out.append(new_line)
            # The twin is the original line verbatim: same indent, same
            # value, same comma state (it keeps the position the rewritten
            # line used to hold).
            out.append(line)
            edit.record(rel, to_new_names(line.strip(), npm_map)[:60],
                        to_old_names(new_line.strip(), npm_map)[:60])
            changed = True
            continue
        out.append(new_line)
        changed |= rewrote
    return out, changed


def rewrite_spec_tokens(text, npm_map, rel, edit, region_key,
                        compat_aliases=False):
    """Rewrite quoted `@pidash/…` specifiers (and regex-escaped ones in Vite
    `find: /…/` literals), confined to the `region_key` object (`paths` in
    tsconfig, `alias` in Vite configs). Anything matching outside that
    region is reported, not changed. See `rewrite_region_lines` for the
    compat-alias window."""
    region = brace_region(text, region_key)
    if region is None:
        # No such section: report mapped specifiers rather than guessing.
        pattern = npm_spec_re(npm_map)
        for m in pattern.finditer(text):
            lineno = text.count("\n", 0, m.start()) + 1
            edit.report(rel, lineno,
                        f"{m.group(1)} outside {region_key}; left alone")
        return text, False
    start, end = region
    head, body, tail = text[:start], text[start:end], text[end:]
    lines = body.split("\n")
    base_lineno = text.count("\n", 0, start)
    new_lines, changed = rewrite_region_lines(lines, npm_map, rel, edit,
                                              base_lineno, region_key,
                                              compat_aliases)
    return head + "\n".join(new_lines) + tail, changed


MOCK_RE_PREFIX = r"vi\.(?:doMock|doUnmock|mock)\s*\(\s*"
IMPORT_RE = re.compile(
    r"(from\s+|import\s*\(\s*|require\s*\(\s*|import\s+|@import\s+|"
    + MOCK_RE_PREFIX + r")([\"'])"
    r"(@pidash/[A-Za-z0-9-]+)((?:/[^\"']*)?)\2"
)


def rewrite_imports(text, npm_map, rel, edit):
    def sub(m):
        prefix, quote, scope_name, rest = (
            m.group(1), m.group(2), m.group(3), m.group(4))
        if scope_name not in npm_map:
            return m.group(0)
        new = npm_map[scope_name]
        edit.record(rel, scope_name + rest, new + rest)
        return f"{prefix}{quote}{new}{rest}{quote}"

    new_text, n = IMPORT_RE.subn(sub, text)
    return new_text, n > 0


def rewrite_detectors(text, npm_map, rel, edit, compat_aliases):
    """Twin escaped old-scope spellings in detector regexes.

    Sweep tests pin detector regexes such as `/@pidash\\/edition/` that flag
    the package however it is spelled. The imports slot rewrites real
    specifiers to the new name, so during the P4a window (both names
    resolve) an untwinned detector stops flagging the new spelling while a
    gate through the old alias slips by unseen. With compat_aliases the
    escaped old scope becomes an alternation covering both scopes; P4b
    collapses the alternation (and any stray old spelling) to the new
    scope. Unmapped scopes are untouched. This pass runs only in the
    imports slot: escaped spellings in spec regions (tsconfig paths, Vite
    `find:` entries) are entries owned by that slot, not detectors.
    """
    scoped = sorted(((o, n) for o, n in npm_map.items()
                     if "/" in o and o.startswith("@")),
                    key=lambda kv: len(kv[0]), reverse=True)
    changed = False
    for old, new in scoped:
        old_esc = old.replace("/", "\\/")
        new_esc = new.replace("/", "\\/")
        old_scope, _, old_rest = old.partition("/")
        new_scope, _, _ = new.partition("/")
        # Scopes are `@` plus word characters and hyphens: safe in an
        # alternation unescaped (re.escape would spell the hyphen `\-`).
        twin = ("@(?:"
                + old_scope[1:]
                + "|"
                + new_scope[1:]
                + ")\\/"
                + old_rest.replace("/", "\\/"))
        if compat_aliases:
            pattern = re.compile(re.escape(old_esc))

            def sub(m, twin=twin, old=old, rel=rel, edit=edit):
                edit.record(rel, old, twin)
                return twin

            text, n = pattern.subn(sub, text)
            changed |= n > 0
        else:
            for source, target in ((twin, new_esc), (old_esc, new_esc)):
                pattern = re.compile(re.escape(source))

                def sub(m, target=target, source=source, rel=rel,
                        edit=edit):
                    edit.record(rel, source, target)
                    return target

                text, n = pattern.subn(sub, text)
                changed |= n > 0
    return text, changed


def rewrite_flag_args(text, cargo_map, npm_map, rel, edit):
    """Rewrite `cargo -p <name>` and `--filter <name>` argument tokens.

    The filler between `cargo` and `-p` never crosses another `-p`, so a
    `-p` on an earlier line cannot swallow the match (a second run would
    otherwise find rewrites the first run missed, breaking idempotency).
    Backslash continuations still match: only a bare `-p` is excluded.
    Filters also match negated (`!`) and quoted forms: an exclusion filter
    such as `--filter='!@pidash/kit'` names the same package and must follow
    the rename, or the exclusion silently stops matching."""
    changed = False
    for old, new in sorted({**cargo_map, **npm_map}.items(),
                           key=lambda kv: len(kv[0]), reverse=True):
        token = re.escape(old)
        for pattern in (
            re.compile(r"(cargo(?:\s+(?!-p\b)[^\s]+)*\s+-p\s+)" + token + r"(?![^\s\"'\]]*[\w.-])"),
            re.compile(r"(--filter[=\s]+['\"]?[!]?)" + token + r"(?=[\s\"'.\]]|$)"),
        ):
            def sub(m, new=new, old=old):
                edit.record(rel, old, new)
                return m.group(1) + new

            text, n = pattern.subn(sub, text)
            changed |= n > 0
    return text, changed


def rewrite_contrib(text, cargo_map, rel, edit):
    """Rewrite package names in CONTRIBUTING.md's example commands.

    `docs/checks/docs.test.mjs` requires every command in CONTRIBUTING.md
    to name real scripts, flags, paths and crates, so `cargo -p` examples
    must follow the rename. The prose "Replace `<old>` with the crate you
    changed" names the same example crate and follows it; nothing else in
    the file is touched.
    """
    text, changed = rewrite_flag_args(text, cargo_map, {}, rel, edit)
    for old, new in sorted(cargo_map.items(),
                           key=lambda kv: len(kv[0]), reverse=True):
        pattern = re.compile(r"(Replace\s+`)" + re.escape(old) + r"`")

        def sub(m, new=new, old=old):
            edit.record(rel, old, new)
            return m.group(1) + new + "`"

        text, n = pattern.subn(sub, text)
        changed |= n > 0
    return text, changed


def rewrite_desk_filters(text, npm_map, rel, edit):
    """Rewrite npm scope tokens in `desktop/tests/*.py` fakes.

    The dev-prep/desktop shell fakes assert exact `pnpm --filter` argv
    (both `--filter <scope>` and bare `"${2}" == "<scope>"` comparisons),
    so they must name the renamed packages. Only `@`-scoped npm names are
    rewritten: the bare `pi-dash` root name also occurs here in prose naming
    the repo itself (which is frozen: packages rename, the repo does not),
    as do `pidash-*` fixtures (release archives, tags, binaries) and kept
    `pidash-ipc` dependency keys.
    """
    changed = False
    scoped = {k: v for k, v in npm_map.items() if k.startswith("@")}
    for old, new in sorted(scoped.items(),
                           key=lambda kv: len(kv[0]), reverse=True):
        pattern = re.compile(r"(?<![\w@.-])" + re.escape(old)
                             + r"(?![\w.-])")

        def sub(m, new=new, old=old):
            edit.record(rel, old, new)
            return new

        text, n = pattern.subn(sub, text)
        changed |= n > 0
    return text, changed


def rewrite_check_tables(text, npm_map, rel, edit):
    """Follow the rename in the web_new check tables (`test-impact`).

    The impact graph resolves `@pidash/*` imports through a hard-coded
    alias map, and its tests assert parsed imports of renamed sources — so
    both must follow the rename or selection silently degrades (unresolved
    imports are not edges). During the P4a -> P4b window both names
    resolve, so the map keeps the old keys and gains twins (never the
    reverse: `@pidash/platform-target` has no new alias and its sources
    keep the old import, so it is not twinned). Parse expectations
    (`from: "@…"`) assert what renamed sources contain and follow the
    rename; resolver behavior cases (`resolveSpecifier("x", "@pidash/…")`)
    prove the old names still resolve and are left alone.
    Only `@`-scoped npm names are touched: repo slugs, release fixtures
    and dependency keys never match these patterns.
    """
    scoped = {k: v for k, v in npm_map.items() if k.startswith("@")}
    changed = False
    if rel.endswith("checks/test-impact.mjs"):
        lines = split_kept(text)
        out = []
        i = 0
        while i < len(lines):
            out.append(lines[i])
            body, _ = split_line(lines[i])
            m = re.match(r'^([ \t]*)\["(' + "|".join(
                re.escape(k) for k in sorted(scoped, key=len, reverse=True)
            ) + r')", ([^\n]*)$', body)
            if m:
                indent, old, rest = m.group(1), m.group(2), m.group(3)
                twin = f'{indent}["{scoped[old]}", {rest}\n'
                nxt = split_line(lines[i + 1])[0] if i + 1 < len(lines) else ""
                if nxt != twin.rstrip("\n"):
                    out.append(twin if lines[i].endswith("\n") else twin.rstrip("\n"))
                    edit.record(rel, old, scoped[old])
                    changed = True
            i += 1
        text = "".join(out)
    if rel.endswith("checks/test-impact.test.mjs"):
        for old, new in sorted(scoped.items(),
                               key=lambda kv: len(kv[0]), reverse=True):
            pattern = re.compile(r'(from:\s*")' + re.escape(old) + r'"')

            def sub(m, new=new, old=old):
                edit.record(rel, old, new)
                return m.group(1) + new + '"'

            text, n = pattern.subn(sub, text)
            changed |= n > 0
    return text, changed


def lex_rust(src):
    """Split Rust source into contiguous `(kind, start, end)` spans where
    `kind` is `'code'`, `'comment'`, or `'string'`.

    Handles `//` line comments (incl. doc comments), nested `/* ... */`
    block comments, cooked `"..."` / `b"..."` / `c"..."` strings (with
    backslash escapes and line continuations), raw `r#*"..."*#` /
    `br#*"..."*#` / `cr#*"..."*#` strings, and char/byte-char literals
    while leaving lifetimes (`'a`) and raw identifiers (`r#type`) as code.
    """
    n = len(src)
    spans = []
    code_start = 0
    i = 0

    def emit_code(end):
        nonlocal code_start
        if end > code_start:
            spans.append(("code", code_start, end))

    def ident_before(pos):
        return pos > 0 and (src[pos - 1].isalnum() or src[pos - 1] == "_")

    while i < n:
        c = src[i]
        nxt = src[i + 1] if i + 1 < n else ""
        # Raw strings: [bc]?r#*"..."*#
        rpos = -1
        if not ident_before(i):
            if c == "r":
                rpos = i
            elif c in ("b", "c") and nxt == "r":
                rpos = i + 1
        if rpos != -1:
            h = rpos + 1
            while h < n and src[h] == "#":
                h += 1
            if h < n and src[h] == '"':
                hashes = h - rpos - 1
                close = '"' + "#" * hashes
                j = src.find(close, h + 1)
                end = n if j == -1 else j + len(close)
                emit_code(i)
                spans.append(("string", i, end))
                i = code_start = end
                continue
        # Cooked byte/C strings: b"..." / c"..."
        if c in ("b", "c") and nxt == '"' and not ident_before(i):
            j = i + 2
            while j < n:
                if src[j] == "\\":
                    j += 2
                    continue
                if src[j] == '"':
                    j += 1
                    break
                j += 1
            emit_code(i)
            spans.append(("string", i, min(j, n)))
            i = code_start = min(j, n)
            continue
        # Byte char literal: b'...'
        if c == "b" and nxt == "'" and not ident_before(i):
            j = i + 2
            if j < n and src[j] == "\\":
                k = src.find("'", j + 2)
                end = (k + 1) if k != -1 else n
            elif j + 1 < n and src[j + 1] == "'":
                end = j + 2
            else:
                i += 1
                continue
            emit_code(i)
            spans.append(("string", i, end))
            i = code_start = end
            continue
        # Cooked string literal: "..."
        if c == '"':
            j = i + 1
            while j < n:
                if src[j] == "\\":
                    j += 2
                    continue
                if src[j] == '"':
                    j += 1
                    break
                j += 1
            emit_code(i)
            spans.append(("string", i, min(j, n)))
            i = code_start = min(j, n)
            continue
        # Char literal vs lifetime: 'x', '\n', '\'', '\x7f', '\u{...}'
        if c == "'":
            if nxt == "\\":
                k = src.find("'", i + 3)
                if k != -1 and "\n" not in src[i:k]:
                    end = k + 1
                    emit_code(i)
                    spans.append(("string", i, end))
                    i = code_start = end
                    continue
            elif i + 2 < n and src[i + 2] == "'" and nxt != "\n":
                end = i + 3
                emit_code(i)
                spans.append(("string", i, end))
                i = code_start = end
                continue
            i += 1
            continue
        # Line comment (incl. /// and //!)
        if c == "/" and nxt == "/":
            j = src.find("\n", i)
            end = n if j == -1 else j
            emit_code(i)
            spans.append(("comment", i, end))
            i = code_start = end
            continue
        # Nested block comment /* ... */
        if c == "/" and nxt == "*":
            depth = 1
            j = i + 2
            while j < n and depth > 0:
                if src[j] == "/" and j + 1 < n and src[j + 1] == "*":
                    depth += 1
                    j += 2
                elif src[j] == "*" and j + 1 < n and src[j + 1] == "/":
                    depth -= 1
                    j += 2
                else:
                    j += 1
            emit_code(i)
            spans.append(("comment", i, j))
            i = code_start = j
            continue
        i += 1
    emit_code(n)
    return spans


def rewrite_rust_crates(text, crate_imports, rel, edit):
    """Rewrite mapped Rust crate names in code and comments/doc-comments.

    String literals are never rewritten, with one narrow exception:
    `rust-api/crates/sdk/tests/surface.rs` embeds `"<sdk>::"` snapshot
    prefixes checked directly against `SURFACE.txt`.
    """
    if not crate_imports:
        return text, False
    pat = re.compile(
        r"\b("
        + "|".join(re.escape(k) for k in sorted(crate_imports, key=len, reverse=True))
        + r")\b"
    )
    surface_pat = (
        re.compile(r"\bpidash_sdk(?=::)")
        if rel == "rust-api/crates/sdk/tests/surface.rs" and "pidash_sdk" in crate_imports
        else None
    )
    out = []
    changed = False

    def sub(m):
        old = m.group(1)
        new = crate_imports[old]
        edit.record(rel, old, new)
        return new

    for kind, start, end in lex_rust(text):
        seg = text[start:end]
        if kind in ("code", "comment"):
            new_seg, n = pat.subn(sub, seg)
            if n:
                changed = True
            out.append(new_seg)
        elif surface_pat is not None:
            new_sdk = crate_imports["pidash_sdk"]
            new_seg, n = surface_pat.subn(
                lambda m, new_sdk=new_sdk: (
                    edit.record(rel, "pidash_sdk::", new_sdk + "::"),
                    new_sdk,
                )[1],
                seg,
            )
            if n:
                changed = True
            out.append(new_seg)
        else:
            out.append(seg)
    return "".join(out), changed


def rewrite_crate_path_refs(text, crate_imports, rel, edit):
    """Rewrite `<old_crate>::` path references in docs, scripts, `SURFACE.txt`
    and guard tests, plus `rust-cloud/scripts/write_guard.py` crate lists.

    Anchoring on `::` avoids touching non-Rust names (e.g. nginx
    `upstream pidash_api` or frozen wire strings).
    """
    if not crate_imports:
        return text, False
    pat = re.compile(
        r"(?:(?<=\\b)|(?<![A-Za-z0-9_]))("
        + "|".join(re.escape(k) for k in sorted(crate_imports, key=len, reverse=True))
        + r")(?=::)"
    )

    def sub(m):
        old = m.group(1)
        new = crate_imports[old]
        edit.record(rel, old + "::", new + "::")
        return new

    text, n = pat.subn(sub, text)
    changed = n > 0
    if rel == "rust-cloud/scripts/write_guard.py":
        for old, new in sorted(crate_imports.items(), key=lambda kv: len(kv[0]), reverse=True):
            if f'"{old}"' in text:
                count = text.count(f'"{old}"')
                text = text.replace(f'"{old}"', f'"{new}"')
                edit.record(rel, f'"{old}"', f'"{new}"', count)
                changed = True
        old_prefix = 'first_seg.startswith("pidash_")'
        new_prefix = 'first_seg.startswith(("opendash_", "pidash_"))'
        if old_prefix in text:
            text = text.replace(old_prefix, new_prefix)
            edit.record(rel, old_prefix, new_prefix)
            changed = True
    return text, changed


def code_slot_for(rel):
    base = rel.rsplit("/", 1)[-1]
    if rel == "CONTRIBUTING.md":
        return "contrib"
    if rel.startswith("desktop/tests/") and rel.endswith(".py"):
        return "deskfilters"
    if rel.endswith("checks/test-impact.mjs"):
        return "checktables"
    if rel.endswith("checks/test-impact.test.mjs"):
        return "checktables"
    if base == "Cargo.toml":
        return "cargo"
    if base.endswith(".rs"):
        return "rust"
    if base == "package.json":
        return "package.json"
    if base == "allowlist.json":
        return "allowlist"
    if base.startswith("tsconfig") and base.endswith(".json"):
        return "tsconfig"
    if base.startswith("vite.config.") or base.startswith("vitest.config."):
        return "vite"
    if base.endswith((".ts", ".tsx", ".js", ".jsx", ".mts", ".cts", ".mjs",
                      ".cjs", ".css")):
        return "imports"
    if base.endswith(FLAG_REWRITE_SUFFIXES):
        return "flags"
    short = base.rsplit("/", 1)[-1]
    if short in ("Dockerfile", "Makefile", "justfile") or short.startswith(
        ("Dockerfile.", "Makefile.", "justfile.")
    ):
        return "flags"
    return None


CRATE_REF_SUFFIXES = (".py", ".md", ".txt", ".ts", ".tsx", ".js", ".mjs",
                      ".yml", ".yaml", ".sh")
CRATE_REF_SKIP_PREFIXES = ("docs/rename/", "tools/rename/")
CRATE_REF_SKIP_NAMES = ("OSS_PIN",)


def run_code_phase(root, cargo_map, npm_map, compat_aliases, dry_run,
                   crate_imports=None):
    crate_imports = crate_imports or {}
    dep_key_map = {
        old.replace("_", "-"): new.replace("_", "-")
        for old, new in crate_imports.items()
    }
    edit = CodeEdit()
    results = {}
    for rel in repo_files(root):
        if is_excluded(rel):
            continue
        base = rel.rsplit("/", 1)[-1]
        if base in LOCK_FILES:
            continue
        slot = code_slot_for(rel)
        text = read_text(root / rel)
        if text is None:
            continue
        changed = False
        in_migration = is_migration_path(rel)
        if slot == "cargo":
            manifest_dir = root / rel.rsplit("/", 1)[0]
            has_lib = (manifest_dir / "src" / "lib.rs").is_file()
            if in_migration:
                text, changed = rewrite_cargo(text, cargo_map, rel, edit,
                                              has_lib=has_lib)
            else:
                keep_ws = workspace_migration_inherited_deps(
                    root, rel, dep_key_map)
                text, changed = rewrite_cargo(
                    text, cargo_map, rel, edit, has_lib=has_lib,
                    crate_imports=crate_imports,
                    keep_workspace_aliases=keep_ws)
        elif slot == "rust":
            if crate_imports and not in_migration:
                text, changed = rewrite_rust_crates(
                    text, crate_imports, rel, edit)
        elif slot == "contrib":
            text, changed = rewrite_contrib(text, cargo_map, rel, edit)
        elif slot == "deskfilters":
            text, changed = rewrite_desk_filters(text, npm_map, rel, edit)
        elif slot == "checktables":
            text, changed = rewrite_imports(text, npm_map, rel, edit)
            text, more = rewrite_flag_args(text, cargo_map, npm_map, rel,
                                           edit)
            changed |= more
            text, more = rewrite_check_tables(text, npm_map, rel, edit)
            changed |= more
        elif slot == "package.json":
            text, changed = rewrite_package_json(text, npm_map, rel, edit,
                                                 compat_aliases)
        elif slot == "allowlist":
            text, changed = rewrite_allowlist(text, npm_map, rel, edit,
                                              compat_aliases)
        elif slot == "tsconfig":
            text, changed = rewrite_spec_tokens(text, npm_map, rel, edit,
                                                "paths", compat_aliases)
        elif slot == "vite":
            text, changed = rewrite_spec_tokens(text, npm_map, rel, edit,
                                                "alias", compat_aliases)
        elif slot == "imports":
            text, changed = rewrite_imports(text, npm_map, rel, edit)
            text, more = rewrite_detectors(text, npm_map, rel, edit,
                                           compat_aliases)
            changed |= more
        elif slot == "flags":
            text, changed = rewrite_flag_args(text, cargo_map, npm_map, rel,
                                              edit)
        else:
            if (crate_imports and not in_migration
                    and not rel.startswith(CRATE_REF_SKIP_PREFIXES)
                    and base not in CRATE_REF_SKIP_NAMES
                    and base.endswith(CRATE_REF_SUFFIXES)):
                text, changed = rewrite_crate_path_refs(
                    text, crate_imports, rel, edit)
            else:
                scan_leftovers(text, cargo_map, npm_map, rel, edit)
                continue
        # A file in a managed slot may also carry flag args (CI scripts in
        # package.json `scripts`, yml-adjacent ts files, …): sweep them.
        if slot in ("package.json", "tsconfig", "vite", "imports"):
            text, more = rewrite_flag_args(text, cargo_map, npm_map, rel,
                                           edit)
            changed |= more
        if (crate_imports and not in_migration
                and slot not in ("cargo", "rust")
                and not rel.startswith(CRATE_REF_SKIP_PREFIXES)
                and base not in CRATE_REF_SKIP_NAMES
                and base.endswith(CRATE_REF_SUFFIXES)):
            text, more = rewrite_crate_path_refs(
                text, crate_imports, rel, edit)
            changed |= more
        if changed:
            results[rel] = text
    if not dry_run:
        for rel, text in results.items():
            write_text(root / rel, text)
    return edit


def scan_leftovers(text, cargo_map, npm_map, rel, edit):
    """Report old names found outside any managed slot; never changes."""
    names = sorted(set(cargo_map) | set(npm_map), key=len, reverse=True)
    if not names:
        return
    pattern = re.compile("|".join(re.escape(n) for n in names))
    for lineno, line in enumerate(text.splitlines(), 1):
        for m in pattern.finditer(line):
            before = line[m.start() - 1] if m.start() > 0 else " "
            after = line[m.end()] if m.end() < len(line) else " "
            # Skip URL/path components (`…/pi-dash`, `.pi-dash/`, `@scope/…`):
            # those are not package slots.
            if before in "/@." or after in "/.-_":
                continue
            if len(edit.reports) >= 500:
                return
            edit.report(rel, lineno, f"{m.group(0)} outside a managed slot")


# ---------------------------------------------------------------------------
# --phase text
# ---------------------------------------------------------------------------

def load_text_list(path):
    text = read_text(path)
    if text is None:
        fail(f"cannot read text-rewrites list {path}")
    entries = []
    current = None
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line == "[[rewrite]]":
            if current is not None:
                entries.append(current)
            current = {"files": [], "old": None, "new": None}
            continue
        if current is None:
            fail(f"text-rewrites list {path}: content before [[rewrite]]")
        if line.startswith("files"):
            m = re.match(r'files\s*=\s*\[(.*)\]\s*$', line)
            if not m:
                fail(f"text-rewrites list {path}: bad files line: {raw}")
            current["files"] = re.findall(r'"((?:[^"\\]|\\.)*)"', m.group(1))
            continue
        m = re.match(r'^(old|new)\s*=\s*"((?:[^"\\]|\\.)*)"\s*$', line)
        if m:
            current[m.group(1)] = m.group(2)
            continue
        fail(f"text-rewrites list {path}: cannot parse line: {raw}")
    if current is not None:
        entries.append(current)
    for entry in entries:
        if not entry["files"] or not entry["old"] or entry["new"] is None:
            fail(f"text-rewrites list {path}: incomplete entry {entry}")
        if entry["old"] in entry["new"]:
            fail(f"text-rewrites list {path}: new contains old "
                 f"({entry['old']!r}); refusing (not idempotent)")
    return entries


def match_globs(rel, patterns):
    return any(fnmatch.fnmatchcase(rel, pat) for pat in patterns)


def run_text_phase(root, entries, frozen_exact, frozen_res, dry_run):
    edit = CodeEdit()
    results = {}
    frozen_set = list(frozen_exact)
    frozen_res = [rx if hasattr(rx, "search") else re.compile(rx)
                  for rx in frozen_res]
    for rel in repo_files(root):
        if is_excluded(rel):
            continue
        if rel.rsplit("/", 1)[-1] in LOCK_FILES:
            continue
        applicable = [e for e in entries if match_globs(rel, e["files"])]
        if not applicable:
            continue
        text = read_text(root / rel)
        if text is None:
            continue
        lines = split_kept(text)
        out = []
        changed = False
        for lineno, line in enumerate(lines, 1):
            body, ending = split_line(line)
            if COPYRIGHT_RE.search(body):
                out.append(line)
                continue
            frozen_hit = None
            for frozen in frozen_set:
                if frozen and frozen in body:
                    frozen_hit = frozen
                    break
            if frozen_hit is None:
                for rx in frozen_res:
                    if rx.search(body):
                        frozen_hit = rx.pattern
                        break
            if frozen_hit is not None:
                for entry in applicable:
                    if entry["old"] in body:
                        edit.report(rel, lineno,
                                    f"skipped (frozen {frozen_hit!r}): {entry['old']!r}")
                out.append(line)
                continue
            for entry in applicable:
                if entry["old"] in body:
                    count = body.count(entry["old"])
                    body = body.replace(entry["old"], entry["new"])
                    edit.record(rel, entry["old"], entry["new"], count)
                    changed = True
            out.append(body + ending)
        if changed:
            results[rel] = "".join(out)
    if not dry_run:
        for rel, text in results.items():
            write_text(root / rel, text)
    return edit


# ---------------------------------------------------------------------------
# Reporting and CLI
# ---------------------------------------------------------------------------

def print_report(edit, dry_run):
    folders = sorted(edit.folders.items())
    if folders:
        width = max(len(folder) for folder, _ in folders)
        print("folder changes:")
        for folder, count in folders:
            print(f"  {folder:<{width}}  {count} rewrite(s)")
    else:
        print("no rewrites")
    distinct = {}
    for old, new, count in edit.rewrites:
        distinct[(old, new)] = distinct.get((old, new), 0) + count
    if distinct:
        print("distinct rewrites:")
        for (old, new), count in sorted(distinct.items()):
            print(f"  {old!r} -> {new!r}  ({count})")
    if edit.reports:
        print(f"reports ({len(edit.reports)}; found, not changed):")
        for rel, lineno, detail in edit.reports[:50]:
            print(f"  {rel}:{lineno}: {detail}")
        if len(edit.reports) > 50:
            print(f"  … and {len(edit.reports) - 50} more")
    if dry_run:
        print("(dry run: nothing written)")


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Pi Dash -> Open Dash bulk rename tool (idempotent).")
    parser.add_argument("--phase", choices=("code", "text"), required=True)
    parser.add_argument("--root", default=".",
                        help="repo root to rewrite (default: cwd)")
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--list", dest="text_list", default=None,
                        help="reviewed text-rewrites.toml (required for --phase text)")
    parser.add_argument("--code-map", default=str(DEFAULT_MAP))
    parser.add_argument("--frozen-doc", default=None,
                        help="frozen-identifiers.md (default: <root>/docs/rename/…)")
    parser.add_argument("--compat-aliases", action="store_true",
                        help="keep old npm names as aliases (P4a window)")
    args = parser.parse_args(argv)

    root = Path(args.root).resolve()
    if args.phase == "code":
        cargo_map, npm_map, compat_file = load_code_map(args.code_map)
        crate_imports = load_crate_imports(args.code_map)
        compat = compat_file or args.compat_aliases
        edit = run_code_phase(root, cargo_map, npm_map, compat, args.dry_run,
                              crate_imports=crate_imports)
    else:
        if not args.text_list:
            fail("--phase text requires --list text-rewrites.toml")
        entries = load_text_list(args.text_list)
        doc = Path(args.frozen_doc) if args.frozen_doc else (
            root / "docs" / "rename" / "frozen-identifiers.md")
        frozen_exact, frozen_res = load_frozen(doc)
        edit = run_text_phase(root, entries, frozen_exact, frozen_res,
                              args.dry_run)
    print_report(edit, args.dry_run)
    return 0


if __name__ == "__main__":
    sys.exit(main())
