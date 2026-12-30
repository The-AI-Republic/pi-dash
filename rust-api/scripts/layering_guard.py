#!/usr/bin/env python3
"""Ratchet: keep handler files thin and operations free of HTTP types.

The handler modules of `crates/api/src` (every module except `surface/`,
`middleware/`, `startup/` and `ops/`) are counted per file for the
constructs that break the layering:

  * R1_DB      `Entity::`, `ActiveModel`, `sea_orm_connection(`,
               `TxConn::new(`, `.begin()`, `sqlx::query`
  * R2_DOMAIN  a direct `pidash_services::domain::` (or imported
               `domain::`) reference
  * R3_READ    a direct call to a `pidash_services::read::` loader
               (naming a type from `read::` is allowed and is not counted;
               qualified calls, imported names, aliases and glob imports
               are all counted)
  * R4_OUTSIDE `pidash_storage::`, `pidash_db::redis::` or a task-enqueue
               call (`enqueue...(`)

The counts are compared with a committed allowlist
(`scripts/layering_allowlist.txt`). A count above its entry, a file with
violations of a rule and no entry, or an entry above the current count fails:
the list is a ratchet and may only fall. A handler file that is not on the
allowlist must have zero of every rule.

One total count is tracked rather than per file: R7_DEFS counts every
`struct Denial` / `enum Denial`, `fn pool_of`, `fn actor`, `fn preamble` and role-constant
definition (`const <ROLE/ADMIN/MEMBER/GUEST name>: <int> = 5|15|20;`) in all
production files under `crates/api/src`, including `surface/`, `middleware/`,
`startup/` and `ops/`. It may only fall as well.

Two rules apply to `crates/services/src/operations/` (outside `legacy/`):

  * R5_HTTP      no `axum`, `http::`, `StatusCode`, `HeaderMap`
  * R6_FRONTEND  no `crate::app_*` or `crate::v1_*` import

They cannot be met until today's operation modules move under `legacy/`,
so they are off in this first version and switched on by the change that
moves them (UOP-10). While off they are reported as disabled.

Test code (`#[cfg(test)]` items and sibling test files) is masked out the
same way `write_guard.py` does. Pure stdlib, no DB.

Usage:
    python3 scripts/layering_guard.py --check   # exit 0 iff counts == allowlist
    python3 scripts/layering_guard.py --seed    # print today's allowlist
"""

import argparse
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from write_guard import lex, mask_cfg_test  # noqa: E402

# Switched on by UOP-10, when operations/* move below operations/legacy/.
OPERATIONS_RULES_ENABLED = False

HANDLER_ROOT = "crates/api/src"
HANDLER_EXEMPT_DIRS = ("surface", "middleware", "startup", "ops")
OPERATIONS_ROOT = "crates/services/src/operations"
OPERATIONS_EXEMPT = ("legacy",)

RULES = ("R1_DB", "R2_DOMAIN", "R3_READ", "R4_OUTSIDE")
TOTAL_RULE = "R7_DEFS"
OPERATIONS_RULES = ("R5_HTTP", "R6_FRONTEND")

# R1: direct entity/transaction access from a handler.
RE_R1 = re.compile(
    r"\bEntity::|\bActiveModel\b|\bsea_orm_connection\s*\(|"
    r"\bTxConn::new\s*\(|\.begin\s*\(\s*\)|\bsqlx::query\b"
)

# R2: direct domain access from a handler, qualified or through a `domain`
# import (`pidash_services::domain` covers the import too).
RE_R2_QUALIFIED = re.compile(r"\bpidash_services::domain\b")
RE_R2_SHORT = re.compile(r"(?<![\w:])domain::")

# R3: a call to a `read::` loader. Qualified calls and calls to functions
# imported by name are counted; type names (capitalised) are not.
RE_R3_QUALIFIED_CALL = re.compile(
    r"(?:\bpidash_services::read|\bread)::[\w:]*\b([a-z_][a-z0-9_]*)\s*\("
)
RE_USE_STMT = re.compile(r"\buse\s+([^;]+);")
RE_READ_PREFIXES = (
    "pidash_services::read::",
    "crate::read::",
    "read::",
)
RE_PUB_FN = re.compile(r"\bpub\s+(?:async\s+)?fn\s+([a-z_][a-z0-9_]*)\b")

# R4: outside systems called from a handler.
RE_R4 = re.compile(
    r"\bpidash_storage::|\bpidash_db::redis::|"
    r"\bpidash_jobs::[\w:]*::enqueue\w*\s*\(|\benqueue[A-Za-z0-9_]*\s*\("
)

# R7: per-file plumbing and role constants, tracked as one total.
RE_R7 = re.compile(
    r"\b(?:struct|enum)\s+Denial\b|\bfn\s+(?:pool_of|actor|preamble)\b|"
    r"\bconst\s+[A-Z][A-Z0-9_]*\s*:\s*"
    r"(?:i8|i16|i32|i64|isize|u8|u16|u32|u64|usize)\s*=\s*(?:5|15|20)\s*;"
)
RE_ROLE_NAME = re.compile(r"ROLE|ADMIN|MEMBER|GUEST")

# R5/R6: operations/ must not name HTTP types or frontend modules.
RE_R5 = re.compile(r"\baxum\b|\bhttp::|\bStatusCode\b|\bHeaderMap\b")
RE_R6 = re.compile(r"\bcrate::(?:app_|v1_)\w*")


def blank_strings(code, spans):
    """Blank string-literal contents so code-rule regexes do not match them."""
    out = list(code)
    for start, end in spans:
        for k in range(start, end):
            if out[k] != "\n":
                out[k] = " "
    return "".join(out)


def production_code(src):
    """Return (comment- and string-blanked production code, sibling test files)."""
    code, spans = lex(src)
    masked, file_mods = mask_cfg_test(code, spans)
    return blank_strings(masked, spans), file_mods


def _split_import_items(text):
    """Split a braced import list on commas outside nested braces."""
    items, depth, start = [], 0, 0
    for idx, ch in enumerate(text):
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
        elif ch == "," and depth == 0:
            items.append(text[start:idx])
            start = idx + 1
    items.append(text[start:])
    return items


def parse_read_imports(code):
    """Return (imported local names, glob flag) from `use ...read::...;`."""
    imported = set()
    glob = False
    for match in RE_USE_STMT.finditer(code):
        stmt = re.sub(r"\s+", " ", match.group(1)).strip()
        rest = None
        for prefix in RE_READ_PREFIXES:
            if stmt.startswith(prefix):
                rest = stmt[len(prefix):].strip()
                break
        if rest is None:
            m = re.match(r"^(?:::)?pidash_services::read::(.*)$", stmt)
            if not m:
                continue
            rest = m.group(1).strip()
        if rest.startswith("{"):
            inner = rest[1:rest.rfind("}")] if "}" in rest else rest[1:]
            items = _split_import_items(inner)
        else:
            items = [rest]
        for item in items:
            item = item.strip()
            if not item or item == "self":
                continue
            parts = re.split(r"\s+as\s+", item, maxsplit=1)
            target = parts[0].strip()
            if target == "*":
                glob = True
                continue
            bound = parts[1].strip() if len(parts) == 2 else target.split("::")[-1].strip()
            if re.fullmatch(r"[a-z_][a-z0-9_]*", bound):
                imported.add(bound)
    return imported, glob


def count_read_calls(code, read_exports=()):
    """Count qualified and imported-by-name calls to read loaders."""
    count = len(RE_R3_QUALIFIED_CALL.findall(code))
    imported, glob = parse_read_imports(code)
    names = set(imported)
    if glob:
        names.update(read_exports)
    for name in names:
        count += len(re.findall(r"(?<![\w:])" + re.escape(name) + r"\s*\(", code))
    return count


def read_exported_functions(root):
    """Names of public functions defined under crates/services/src/read."""
    base = root / "crates" / "services" / "src" / "read"
    names = set()
    if not base.is_dir():
        return names
    for path in sorted(base.rglob("*.rs")):
        src = path.read_text(encoding="utf-8")
        code, _ = production_code(src)
        for match in RE_PUB_FN.finditer(code):
            names.add(match.group(1))
    return names


def count_rule(code, rule, read_exports=()):
    if rule == "R1_DB":
        return len(RE_R1.findall(code))
    if rule == "R2_DOMAIN":
        return len(RE_R2_QUALIFIED.findall(code)) + len(RE_R2_SHORT.findall(code))
    if rule == "R3_READ":
        return count_read_calls(code, read_exports)
    if rule == "R4_OUTSIDE":
        return len(RE_R4.findall(code))
    raise ValueError(rule)


def count_r7(code):
    total = 0
    for match in RE_R7.finditer(code):
        text = match.group(0)
        if text.startswith("const "):
            name = text.split()[1].split(":")[0]
            if not RE_ROLE_NAME.search(name):
                continue
        total += 1
    return total


def collect_api_files(root, handler_only=True):
    """Yield (relpath, code) for production files under crates/api/src.

    With handler_only, skip the exempt directories. R7 counts every
    production file under crates/api/src, so collect_counts also reads the
    exempt ones.
    """
    base = root / HANDLER_ROOT
    if not base.is_dir():
        print("error: no %s under %s" % (HANDLER_ROOT, root), file=sys.stderr)
        sys.exit(2)
    entries = []
    skip_files = set()
    for path in sorted(base.rglob("*.rs")):
        rel = path.relative_to(root).as_posix()
        parts = path.relative_to(base).parts
        exempt = len(parts) > 1 and parts[0] in HANDLER_EXEMPT_DIRS
        src = path.read_text(encoding="utf-8")
        code, file_mods = production_code(src)
        for mod in file_mods:
            skip_files.add(path.parent / (mod + ".rs"))
            skip_files.add(path.parent / mod / "mod.rs")
        entries.append((path, rel, exempt, code))
    for path, rel, exempt, code in entries:
        if path in skip_files:
            continue
        if handler_only and exempt:
            continue
        yield rel, code


def collect_handler_files(root):
    """Yield (relpath, code) for production files in the handler modules."""
    yield from collect_api_files(root, handler_only=True)


def collect_operations_files(root):
    base = root / OPERATIONS_ROOT
    if not base.is_dir():
        return
    for path in sorted(base.rglob("*.rs")):
        rel = path.relative_to(root).as_posix()
        parts = path.relative_to(base).parts
        if parts and parts[0] in OPERATIONS_EXEMPT:
            continue
        src = path.read_text(encoding="utf-8")
        code, _ = production_code(src)
        yield rel, code


def collect_counts(root):
    """Return (counts, totals) where counts maps (rel, rule) -> count."""
    counts = {}
    totals = {rule: 0 for rule in RULES}
    totals[TOTAL_RULE] = 0
    files = 0
    read_exports = read_exported_functions(root)
    for rel, code in collect_handler_files(root):
        files += 1
        for rule in RULES:
            n = count_rule(code, rule, read_exports)
            if n:
                counts[(rel, rule)] = n
                totals[rule] += n
    for _rel, code in collect_api_files(root, handler_only=False):
        totals[TOTAL_RULE] += count_r7(code)
    return counts, totals, files


def collect_operations_violations(root):
    hits = []
    for rel, code in collect_operations_files(root):
        if RE_R5.search(code):
            hits.append((rel, "R5_HTTP", len(RE_R5.findall(code))))
        if RE_R6.search(code):
            hits.append((rel, "R6_FRONTEND", len(RE_R6.findall(code))))
    return hits


def read_allowlist(path):
    """Return ({(rel, rule): count}, {total_rule: count})."""
    entries = {}
    totals = {}
    if not path.exists():
        return entries, totals
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        parts = [p.strip() for p in line.split("|")]
        if len(parts) != 3:
            raise ValueError("bad allowlist line: %r" % raw)
        name, rule, value = parts
        try:
            n = int(value)
        except ValueError:
            raise ValueError("bad allowlist count: %r" % raw)
        if name == "TOTAL":
            totals[rule] = n
        else:
            entries[(name, rule)] = n
    return entries, totals


def render_allowlist(counts, totals):
    lines = [
        "# Layering guard allowlist (rust-api/scripts/layering_guard.py).",
        "# Format: <path> | <rule> | <count>; TOTAL | R7_DEFS | <count>.",
        "# Counts may only fall: lower an entry in the PR that removes sites.",
    ]
    for (rel, rule), n in sorted(counts.items()):
        lines.append("%s | %s | %d" % (rel, rule, n))
    lines.append("TOTAL | %s | %d" % (TOTAL_RULE, totals[TOTAL_RULE]))
    return lines


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", default=None,
                        help="rust-api directory (default: script's parent)")
    parser.add_argument("--allowlist", default=None,
                        help="allowlist path (default: <root>/scripts/layering_allowlist.txt)")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--check", action="store_true")
    mode.add_argument("--seed", action="store_true")
    args = parser.parse_args(argv)

    root = Path(args.root) if args.root else Path(__file__).resolve().parent.parent
    allow_path = (Path(args.allowlist) if args.allowlist
                  else root / "scripts" / "layering_allowlist.txt")
    counts, totals, files = collect_counts(root)

    if args.seed:
        for line in render_allowlist(counts, totals):
            print(line)
        return 0

    errors = []
    listed, listed_totals = read_allowlist(allow_path)
    for (rel, rule), actual in sorted(counts.items()):
        expected = listed.get((rel, rule))
        if expected is None:
            errors.append("%s: %s count %d has no allowlist entry "
                          "(a handler file off the allowlist must have zero)"
                          % (rel, rule, actual))
        elif actual > expected:
            errors.append("%s: %s count %d is above allowlist %d (ratchet)"
                          % (rel, rule, actual, expected))
        elif actual < expected:
            errors.append("%s: %s count %d is below allowlist %d; lower the entry"
                          % (rel, rule, actual, expected))
    for (rel, rule), expected in sorted(listed.items()):
        if (rel, rule) not in counts:
            errors.append("%s: %s allowlist %d but no sites remain; remove the entry"
                          % (rel, rule, expected))
    expected_total = listed_totals.get(TOTAL_RULE, 0)
    actual_total = totals[TOTAL_RULE]
    if actual_total > expected_total:
        errors.append("TOTAL: %s is %d, above allowlist %d (ratchet)"
                      % (TOTAL_RULE, actual_total, expected_total))
    elif actual_total < expected_total:
        errors.append("TOTAL: %s is %d, below allowlist %d; lower the entry"
                      % (TOTAL_RULE, actual_total, expected_total))

    ops_hits = []
    if OPERATIONS_RULES_ENABLED:
        ops_hits = collect_operations_violations(root)
        for rel, rule, n in ops_hits:
            errors.append("%s: %s count %d (must be zero)" % (rel, rule, n))

    for rule in RULES:
        print("layering_guard_%s=%d" % (rule, totals[rule]))
    print("layering_guard_%s=%d" % (TOTAL_RULE, totals[TOTAL_RULE]))
    print("layering_guard_files=%d" % files)
    print("layering_guard_allowlist_entries=%d" % len(listed))
    print("layering_guard_operations_rules=%s"
          % ("on" if OPERATIONS_RULES_ENABLED else "off (enabled by UOP-10)"))
    if errors:
        for error in errors:
            print("error: " + error, file=sys.stderr)
        return 1
    print("layering_guard: OK (%d handler files, %d allowlist entries)"
          % (files, len(listed)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
