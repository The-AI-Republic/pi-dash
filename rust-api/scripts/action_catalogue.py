#!/usr/bin/env python3
"""Action catalogue generator and checker for the Rust API.

Parses every static `.route(...)` registration under `crates/api/src` and
writes `docs/operations/catalogue.json` and `docs/operations/catalogue.md`.
Each catalogue record is one user action: its id, aggregate, kind, family,
frontends, scope, migration state, handler files, and one endpoint entry per
route with the route location, handler function, file and line range, and the
contract suite that covers it.

Usage:
    python3 scripts/action_catalogue.py --emit
    python3 scripts/action_catalogue.py --check
    python3 scripts/action_catalogue.py --family issue
    python3 scripts/action_catalogue.py --report

`--check` exits non-zero when any static route has no record in the catalogue,
when a record owns the same route twice, or when the catalogue is malformed.
It does not check line numbers: run `--emit` after shifting code so the stored
line ranges stay current.

The 77 multi-frontend write actions are seeded below with their ids and
frontend pairing. Routes that are not part of a seeded action get a
provisional out-of-scope record named `auto.<frontend>.<module>.<handler>`;
later catalogue work replaces those records with proper actions.

Pure stdlib, no DB. Paths inside the catalogue are relative to `rust-api/`.
"""

import argparse
import json
import re
import sys
from collections import defaultdict
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))
from write_guard import lex, mask_cfg_test  # noqa: E402

DEFAULT_ROOT = SCRIPT_DIR.parent
CATALOGUE_REL = Path("docs/operations/catalogue.json")
MARKDOWN_REL = Path("docs/operations/catalogue.md")
SRC_REL = Path("crates/api/src")
CONTRACT_REL = Path("contract-tests")

SCHEMA_VERSION = 1
STATES = (
    "inventoried",
    "covered",
    "operation-built",
    "web-migrated",
    "v1-migrated",
    "mcp-migrated",
    "migrated",
    "cleaned",
)
FRONTENDS = ("web", "v1", "mcp")

HTTP_METHODS = ("get", "post", "put", "patch", "delete", "head", "options", "trace", "any")
READ_METHODS = {"GET", "HEAD", "OPTIONS", "TRACE", "ANY"}

RE_ROUTE_CALL = re.compile(r"\.route\s*\(")
RE_METHOD_CALL = re.compile(r"(?<![A-Za-z0-9_])(?:axum\s*::\s*routing\s*::\s*)?(" +
                            "|".join(HTTP_METHODS) + r")\s*\(")
RE_ZERO_ARG_CALL = re.compile(r"(?<![A-Za-z0-9_:])([a-z_][A-Za-z0-9_]*)\s*\(\s*\)")
RE_FN_DEF = re.compile(
    r"\b(?:pub(?:\s*\([^)]*\))?\s+)?(?:default\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?fn\s+"
    r"([A-Za-z_][A-Za-z0-9_]*)"
)
RE_CONST_DEF = re.compile(
    r"\b(?:pub(?:\s*\([^)]*\))?\s+)?const\s+([A-Z][A-Z0-9_]*|TABLE)\s*:\s*&\s*"
    r"(?:'static\s+)?str\s*=\s*([^;]+);"
)
RE_MOD_DECL = re.compile(r"\bmod\s+(?:r#)?([A-Za-z_][A-Za-z0-9_]*)\s*;")
RE_PATH_EXPR = re.compile(r"^(?:r#)?[A-Za-z_][A-Za-z0-9_]*(?:\s*::\s*(?:r#)?[A-Za-z_][A-Za-z0-9_]*)*$")

# Contract suite fallback by crate module for routes whose module name is not
# itself a contract suite directory.
SUITE_FOR_MODULE = {
    "v1_assets": "api_assets_stickies_intake",
    "runner_enroll": "runner",
    "runner_runs": "runner",
    "runner_sessions": "runner",
    "edge_shadow": "web_edge",
    "overlay": "foundation",
}


class ParseError(Exception):
    pass


# ---------------------------------------------------------------------------
# Rust lexing helpers


def blank_strings(text, spans):
    out = list(text)
    for a, b in spans:
        for i in range(max(a, 0), min(b, len(out))):
            if out[i] != "\n":
                out[i] = " "
    # Blank char and byte literals too: a literal `'{'` or `'}'` must not
    # disturb brace matching. Lifetimes have no closing quote and stay put.
    i = 0
    n = len(out)
    while i < n:
        if out[i] == "'" and not (i + 1 < n and out[i + 1] == "'"):
            j = i + 1
            if j < n and out[j] == "\\":
                j += 2
                if j < n and out[j - 1] == "u" and j < n and out[j] == "{":
                    end = "".join(out).find("}", j)
                    j = (end + 2) if end != -1 else min(n, j + 2)
                elif j < n:
                    pass
                # handle \xNN
                if j < n and out[j - 1] == "x":
                    j += 2
            else:
                j += 1
            if j < n and out[j] == "'":
                for k in range(i + 1, j):
                    if out[k] != "\n":
                        out[k] = " "
                i = j + 1
                continue
        i += 1
    return "".join(out)


def split_top_level(text, skeleton):
    """Split `text` on top-level commas, using `skeleton` for nesting."""
    parts = []
    depth = 0
    start = 0
    for i, ch in enumerate(skeleton):
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth -= 1
        elif ch == "," and depth == 0:
            parts.append(text[start:i])
            start = i + 1
    parts.append(text[start:])
    return parts


def matching_close(skeleton, open_idx):
    """Index just past the delimiter matching skeleton[open_idx]."""
    pairs = {"(": ")", "[": "]", "{": "}"}
    opener = skeleton[open_idx]
    closer = pairs[opener]
    depth = 1
    i = open_idx + 1
    while i < len(skeleton) and depth:
        ch = skeleton[i]
        if ch == opener:
            depth += 1
        elif ch == closer:
            depth -= 1
        i += 1
    return i


def parse_string_literal(expr):
    expr = expr.strip()
    if expr.startswith("&"):
        expr = expr[1:].strip()
    m = re.match(r'^r(#*)"(.*)"\1$', expr, re.S)
    if m:
        return m.group(2)
    if len(expr) >= 2 and expr[0] == '"' and expr[-1] == '"':
        body = expr[1:-1]
        out = []
        i = 0
        escapes = {"n": "\n", "t": "\t", "r": "\r", "0": "\0", "\\": "\\", '"': '"', "'": "'"}
        while i < len(body):
            ch = body[i]
            if ch == "\\" and i + 1 < len(body):
                nxt = body[i + 1]
                if nxt in escapes:
                    out.append(escapes[nxt])
                    i += 2
                    continue
                if nxt == "x" and i + 3 < len(body):
                    try:
                        out.append(chr(int(body[i + 2:i + 4], 16)))
                        i += 4
                        continue
                    except ValueError:
                        pass
                if nxt == "u" and i + 2 < len(body) and body[i + 2] == "{":
                    end = body.find("}", i + 3)
                    if end != -1:
                        try:
                            out.append(chr(int(body[i + 3:end], 16)))
                            i = end + 1
                            continue
                        except ValueError:
                            pass
                if nxt == "\n":
                    i += 2
                    continue
                out.append(nxt)
                i += 2
                continue
            out.append(ch)
            i += 1
        return "".join(out)
    return None


# ---------------------------------------------------------------------------
# Source model


class SourceFile:
    def __init__(self, root, path):
        self.path = path
        self.rel = path.relative_to(root).as_posix()
        self.src = path.read_text()
        code, spans = lex(self.src)
        masked, file_mods = mask_cfg_test(code, spans)
        self.masked = masked
        self.spans = spans
        self.skeleton = blank_strings(masked, spans)
        self.file_mods = set(file_mods)
        self.mod = None
        self.fns = {}
        self.consts = {}
        self.uses = {}

    def line_of(self, offset):
        return self.masked[:offset].count("\n") + 1


def index_functions(sf):
    masked = sf.masked
    skeleton = sf.skeleton
    for m in RE_FN_DEF.finditer(skeleton):
        name = m.group(1)
        # Find the body opening brace or a declaration semicolon. Angle
        # brackets are ignored: generics live inside the signature parens,
        # and a `>` in `->` or a trailing generic return type is not a
        # delimiter here.
        i = m.end()
        depth = 0
        brace = None
        while i < len(skeleton):
            ch = skeleton[i]
            if ch in "([":
                depth += 1
            elif ch in ")]":
                depth -= 1
            elif ch == ";" and depth == 0:
                break
            elif ch == "{" and depth == 0:
                brace = i
                break
            i += 1
        if brace is None:
            continue
        end = matching_close(skeleton, brace)
        start_line = sf.line_of(m.start())
        end_line = sf.line_of(end - 1)
        body = masked[brace:end]
        existing = sf.fns.get(name)
        if existing is None:
            sf.fns[name] = (start_line, end_line, body)
        else:
            # Duplicate names outside cfg(test) live in inline helper
            # modules; keep the first and leave the duplicate out of the
            # module-level index.
            pass


def index_consts(sf):
    for m in RE_CONST_DEF.finditer(sf.skeleton):
        name = m.group(1)
        expr = sf.masked[m.start(2):m.end(2)].strip()
        sf.consts[name] = expr


def parse_use_tree(text, prefix=None):
    """Parse a Rust use tree into [(segments, alias)] entries."""
    text = text.strip()
    if not text:
        return []
    if text.startswith("::"):
        text = text[2:]
    # Split off `as alias`
    alias = None
    m = re.match(r"^(.*?)\s+as\s+(?:r#)?([A-Za-z_][A-Za-z0-9_]*)$", text, re.S)
    if m:
        text, alias = m.group(1).strip(), m.group(2)
    # Find a top-level `{...}`
    brace = text.find("{")
    if brace != -1:
        end = text.rfind("}")
        if end > brace:
            head = text[:brace].strip()
            base = [s.strip() for s in head.split("::") if s.strip()] if head else []
            inner = text[brace + 1:end]
            entries = []
            for part in split_use_commas(inner):
                part = part.strip()
                if not part:
                    continue
                entries.extend(parse_use_tree(part, (prefix or []) + base))
            return entries
    segs = [s.strip().replace("r#", "") for s in text.split("::") if s.strip()]
    if not segs:
        return []
    if alias is None:
        alias = segs[-1]
    elif segs and segs[-1] == "self":
        alias = segs[-2] if len(segs) > 1 else "self"
    return [((prefix or []) + segs, alias)]


def split_use_commas(text):
    parts = []
    depth = 0
    start = 0
    for i, ch in enumerate(text):
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
        elif ch == "," and depth == 0:
            parts.append(text[start:i])
            start = i + 1
    parts.append(text[start:])
    return parts


EXTERNAL_CRATES = {
    "std", "core", "alloc", "axum", "tokio", "serde", "serde_json", "chrono",
    "uuid", "sea_orm", "sea_query", "sqlx", "tower", "tower_http", "http",
    "hyper", "futures", "bytes", "tracing", "log", "anyhow", "thiserror",
    "reqwest", "url", "regex", "rand", "base64", "sha2", "hmac", "hex",
    "jsonwebtoken", "argon2", "cookie", "time", "indexmap", "parking_lot",
    "dashmap", "once_cell", "lazy_static", "async_trait", "mime", "mime_guess",
    "tempfile", "percent_encoding", "unicode_normalization", "pidash_services",
    "pidash_db", "pidash_sdk", "pidash_compat", "pidash_auth", "pidash_jobs",
    "opendash_services", "opendash_db", "opendash_sdk", "opendash_api",
    "pidash_cloud_db", "pidash_api",
}


def build_lexicon(files):
    """Build module -> file map, per-file module path, fns/consts/uses."""
    by_rel = {sf.rel: sf for sf in files}

    def child_path(parent_sf, name):
        base = Path(parent_sf.rel)
        if base.name in ("lib.rs", "main.rs", "mod.rs"):
            directory = base.parent
        else:
            directory = base.with_suffix("")
        for cand in (directory / (name + ".rs"), directory / name / "mod.rs"):
            rel = cand.as_posix()
            if rel in by_rel:
                return by_rel[rel]
        return None

    mod_to_file = {}
    roots = []
    for sf in files:
        if sf.rel == "crates/api/src/lib.rs" or sf.rel.endswith("/main.rs"):
            roots.append(sf)
    if not roots:
        # Fallback: treat any top-level .rs file as a root module.
        roots = [sf for sf in files if "/" not in sf.rel[len("crates/api/src/"):]]

    def walk(sf, mod_tuple, seen):
        if sf.rel in seen:
            return
        seen.add(sf.rel)
        sf.mod = mod_tuple
        mod_to_file[mod_tuple] = sf
        for m in RE_MOD_DECL.finditer(sf.skeleton):
            name = m.group(1)
            child = child_path(sf, name)
            if child is not None:
                walk(child, mod_tuple + (name,), seen)

    for root in roots:
        if root.rel == "crates/api/src/lib.rs":
            walk(root, (), set())
        elif root.rel == "crates/api/src/main.rs":
            walk(root, (), set())

    # Any unreachable source file gets a module path derived from its path
    # so it can still be indexed (and reported by tests if it has routes).
    for sf in files:
        if sf.mod is None:
            rel_parts = sf.rel[len("crates/api/src/"):].split("/")
            if rel_parts[-1] in ("mod.rs", "lib.rs", "main.rs"):
                rel_parts = rel_parts[:-1]
            else:
                rel_parts[-1] = rel_parts[-1][:-3]
            mod_tuple = tuple(p for p in rel_parts if p)
            sf.mod = mod_tuple
            mod_to_file.setdefault(mod_tuple, sf)

    for sf in files:
        index_functions(sf)
        index_consts(sf)
        # Parse top-level use statements.
        sk = sf.skeleton
        for m in re.finditer(r"\buse\s+", sk):
            start = m.end()
            semi = sk.find(";", start)
            if semi == -1:
                continue
            text = sf.masked[start:semi]
            for segs, alias in parse_use_tree(text):
                if not segs:
                    continue
                if segs[0] in EXTERNAL_CRATES or segs[0] == "crate":
                    pass
                target = resolve_module_path(segs, sf.mod, mod_to_file, strip_leaf=True)
                if target is None:
                    continue
                mod_tuple, leaf = target
                sf.uses[alias] = (mod_tuple, leaf)

    return by_rel, mod_to_file


def resolve_module_path(segs, current_mod, mod_to_file, strip_leaf=True):
    """Resolve `segs` to (module_tuple, leaf_or_None).

    Tries the whole tuple as a module first; when not a module and
    `strip_leaf`, treats the last segment as an item in the parent module.
    Returns None when the path is external or unknown.
    """
    if not segs:
        return None
    first = segs[0]
    if first == "crate":
        base = ()
        rest = segs[1:]
    elif first == "self":
        base = current_mod
        rest = segs[1:]
    elif first == "super":
        base = current_mod
        rest = segs
        while rest and rest[0] == "super":
            base = base[:-1]
            rest = rest[1:]
    elif first in EXTERNAL_CRATES:
        return None
    else:
        if current_mod + (first,) in mod_to_file:
            base = current_mod
            rest = segs
        elif (first,) in mod_to_file:
            base = ()
            rest = segs
        else:
            return None

    if not rest:
        if base in mod_to_file:
            return (base, None)
        return None
    if base + tuple(rest) in mod_to_file:
        return (base + tuple(rest), None)
    if strip_leaf and len(rest) >= 1 and base + tuple(rest[:-1]) in mod_to_file:
        return (base + tuple(rest[:-1]), rest[-1])
    return None


def resolve_qualifier(parts, sf, mod_to_file):
    """Resolve a `::` path used in code to (module_tuple, item_name)."""
    if len(parts) == 1:
        name = parts[0]
        if name in sf.fns or name in sf.consts:
            return (sf.mod, name)
        if name in sf.uses:
            mod_tuple, leaf = sf.uses[name]
            if leaf is not None:
                return (mod_tuple, leaf)
        # fallback: unique function or const elsewhere
        return None
    first = parts[0]
    alias_target = sf.uses.get(first) if first not in ("crate", "self", "super") else None
    if alias_target is not None:
        mod_tuple, leaf = alias_target
        if leaf is not None:
            # `alias::rest` where alias was a function/const: not a module.
            return None
        rest = parts[1:]
        base = mod_tuple
        if base + tuple(rest[:-1]) in mod_to_file:
            return (base + tuple(rest[:-1]), rest[-1])
        return None
    if first == "crate":
        base = ()
        rest = parts[1:]
    elif first == "self":
        base = sf.mod
        rest = parts[1:]
    elif first == "super":
        base = sf.mod
        rest = parts
        while rest and rest[0] == "super":
            base = base[:-1]
            rest = rest[1:]
    elif sf.mod + (first,) in mod_to_file:
        base = sf.mod
        rest = parts
    elif (first,) in mod_to_file:
        base = ()
        rest = parts
    elif first in EXTERNAL_CRATES:
        return None
    else:
        return None
    if not rest:
        return None
    target_mod = base + tuple(rest[:-1])
    if target_mod in mod_to_file:
        return (target_mod, rest[-1])
    return None


def resolve_handler(expr, sf, by_rel, mod_to_file):
    expr = expr.strip()
    if expr.startswith("&"):
        expr = expr[1:].strip()
    if not RE_PATH_EXPR.match(expr):
        return None
    parts = [p.strip().replace("r#", "") for p in expr.split("::")]
    # Direct lookup with alias resolution for single segments.
    if len(parts) == 1:
        name = parts[0]
        if name in sf.fns:
            s, e, _ = sf.fns[name]
            return (sf.rel, name, s, e)
        if name in sf.uses:
            mod_tuple, leaf = sf.uses[name]
            target = mod_to_file.get(mod_tuple)
            if target is not None and leaf in target.fns:
                s, e, _ = target.fns[leaf]
                return (target.rel, leaf, s, e)
        # unique fallback across all files (only if unambiguous)
        hits = []
        for rel, other in by_rel.items():
            if name in other.fns:
                hits.append((other, name))
        if len(hits) == 1:
            other, fn = hits[0]
            s, e, _ = other.fns[fn]
            return (other.rel, fn, s, e)
        return None
    resolved = resolve_qualifier(parts, sf, mod_to_file)
    if resolved is None:
        return None
    mod_tuple, fn = resolved
    target = mod_to_file.get(mod_tuple)
    if target is None or fn not in target.fns:
        return None
    s, e, _ = target.fns[fn]
    return (target.rel, fn, s, e)


def resolve_const(expr, sf, by_rel, mod_to_file, depth=0):
    if depth > 10:
        return None
    lit = parse_string_literal(expr)
    if lit is not None:
        return lit
    expr = expr.strip()
    if expr.startswith("&"):
        expr = expr[1:].strip()
    if not RE_PATH_EXPR.match(expr):
        return None
    parts = [p.strip().replace("r#", "") for p in expr.split("::")]
    target = None
    if len(parts) == 1:
        name = parts[0]
        if name in sf.consts:
            target = (sf, name)
        elif name in sf.uses:
            mod_tuple, leaf = sf.uses[name]
            f = mod_to_file.get(mod_tuple)
            if f is not None and leaf in f.consts:
                target = (f, leaf)
        else:
            hits = [(f, name) for f in by_rel.values() if name in f.consts]
            if len(hits) == 1:
                target = hits[0]
    else:
        resolved = resolve_qualifier(parts, sf, mod_to_file)
        if resolved is not None:
            mod_tuple, name = resolved
            f = mod_to_file.get(mod_tuple)
            if f is not None and name in f.consts:
                target = (f, name)
    if target is None:
        return None
    f, name = target
    return resolve_const(f.consts[name], f, by_rel, mod_to_file, depth + 1)


# ---------------------------------------------------------------------------
# Route parsing


def frontend_for(rel, path):
    module = rel[len("crates/api/src/"):].split("/")[0]
    if module.startswith("v1_") or path.startswith("/api/v1/"):
        return "v1"
    return "web"


def contract_suite_for(rel, root):
    module = rel[len("crates/api/src/"):].split("/")[0]
    if module.endswith(".rs"):
        module = module[:-3]
    suite = SUITE_FOR_MODULE.get(module, module)
    if (root / CONTRACT_REL / suite).is_dir():
        return suite
    return None


def extract_methods(router_text, router_skel, sf, by_rel, mod_to_file, depth=0, seen_helpers=None):
    if depth > 6:
        return []
    if seen_helpers is None:
        seen_helpers = set()
    out = []
    # Direct method calls in the router expression.
    for m in RE_METHOD_CALL.finditer(router_skel):
        method = m.group(1)
        open_idx = m.end() - 1
        close_idx = matching_close(router_skel, open_idx)
        arg = router_text[open_idx + 1:close_idx - 1].strip()
        if arg.endswith(","):
            arg = arg[:-1].rstrip()
        handler = None
        if RE_PATH_EXPR.match(arg):
            parts = [p.strip() for p in arg.split("::")]
            if parts and parts[-1] == "proxy":
                continue
            handler = "::".join(p.replace("r#", "") for p in parts)
        elif arg:
            # A closure or non-path router expression: keep the endpoint
            # with no named handler.
            handler = None
        out.append((method.upper(), handler, arg))
    # Expand zero-argument helper functions returning a MethodRouter.
    for m in RE_ZERO_ARG_CALL.finditer(router_skel):
        fname = m.group(1)
        if fname in HTTP_METHODS:
            continue
        if fname in seen_helpers:
            continue
        resolved = resolve_handler(fname, sf, by_rel, mod_to_file)
        if not resolved:
            continue
        frel, fn, s, e = resolved
        if fn in seen_helpers:
            continue
        target = by_rel[frel]
        body = target.fns[fn][2]
        if not re.search(r"(?<![A-Za-z0-9_)])(" + "|".join(HTTP_METHODS) + r")\s*\(", body):
            continue
        # Parse the helper body as a mini router expression in its own
        # file context: lex the body slice independently so offsets are
        # relative to the slice.
        hcode, hspans = lex(body)
        helper_skel = blank_strings(hcode, hspans)
        helper_text = hcode
        seen_helpers.add(fn)
        for method, handler, arg in extract_methods(
            helper_text, helper_skel, target, by_rel, mod_to_file, depth + 1, seen_helpers
        ):
            if handler is not None:
                # Resolve the handler in the helper's file context later by
                # tagging it; caller resolves against owning file. Here we
                # resolve immediately and emit the canonical ref.
                hres = resolve_handler(handler, target, by_rel, mod_to_file)
                if hres is not None:
                    hrel, hname, hs, he = hres
                    out.append((method, f"{hname}@{hrel}:{hs}:{he}", handler))
                else:
                    out.append((method, handler, arg))
            else:
                out.append((method, None, arg))
    return out


def parse_routes(root):
    """Return (endpoints, dynamic_routes, diagnostics) for `root`."""
    src_root = root / SRC_REL
    files = []
    if not src_root.is_dir():
        return [], [], [f"missing source directory: {src_root}"]
    for path in sorted(src_root.rglob("*.rs")):
        rel = path.relative_to(root).as_posix()
        if "/tests/" in rel or rel.endswith("/tests.rs"):
            continue
        files.append(SourceFile(root, path))
    by_rel, mod_to_file = build_lexicon(files)

    endpoints = []
    dynamic = []
    diagnostics = []
    for sf in files:
        sk = sf.skeleton
        for m in RE_ROUTE_CALL.finditer(sk):
            open_idx = m.end() - 1
            close_idx = matching_close(sk, open_idx)
            args_text = sf.masked[open_idx + 1:close_idx - 1]
            args_skel = sk[open_idx + 1:close_idx - 1]
            parts_text = split_top_level(args_text, args_skel)
            parts_skel = split_top_level(args_skel, args_skel)
            pairs = [
                (t, s) for t, s in zip(parts_text, parts_skel) if t.strip()
            ]
            if len(pairs) < 2:
                continue
            path = resolve_const(pairs[0][0], sf, by_rel, mod_to_file)
            line = sf.line_of(m.start())
            if path is None:
                dynamic.append({
                    "route_file": sf.rel,
                    "route_line": line,
                    "path_expr": pairs[0][0].strip(),
                })
                continue
            router_text = ",".join(t for t, _ in pairs[1:]).strip()
            router_skel = ",".join(s for _, s in pairs[1:]).strip()
            methods = extract_methods(router_text, router_skel, sf, by_rel, mod_to_file)
            for method, handler, raw_arg in methods:
                if handler and "@" in handler:
                    hname, rest = handler.split("@", 1)
                    hrel, hs, he = rest.split(":")
                    hfile, hstart, hend = hrel, int(hs), int(he)
                    href = raw_arg
                else:
                    href = raw_arg if raw_arg else handler
                    hres = resolve_handler(handler, sf, by_rel, mod_to_file) if handler else None
                    if hres is not None:
                        hfile, hname, hstart, hend = hres
                    else:
                        hfile, hname, hstart, hend = None, handler, None, None
                        if handler:
                            diagnostics.append(
                                f"unresolved handler {handler!r} at {sf.rel}:{line}"
                            )
                fe = frontend_for(sf.rel, path)
                endpoints.append({
                    "frontend": fe,
                    "method": method,
                    "path": path,
                    "route_file": sf.rel,
                    "route_line": line,
                    "handler": hname,
                    "handler_ref": href,
                    "handler_file": hfile,
                    "handler_line_range": [hstart, hend] if hstart is not None else None,
                    "contract_suite": contract_suite_for(sf.rel, root),
                    "test_files": [],
                })
    return endpoints, dynamic, diagnostics


# ---------------------------------------------------------------------------
# Seed actions: the 77 write actions exposed on two or more of web, v1 and
# MCP. Selectors are `<frontend> <METHOD> <path>` with path parameters
# collapsed to `{}`.


def normalize_path(path):
    return re.sub(r"\{[^}]+\}", "{}", path)


def endpoint_key(ep):
    return (ep["frontend"], ep["method"], ep["path"])


def endpoint_norm_key(ep):
    return (ep["frontend"], ep["method"], normalize_path(ep["path"]))


def parse_selector(selector):
    frontend, method, path = selector.split(" ", 2)
    return (frontend, method, path)


def auto_group_key(ep):
    if ep.get("handler_file") and ep.get("handler"):
        stem = ep["handler_file"]
        if stem.startswith("crates/api/src/"):
            stem = stem[len("crates/api/src/"):]
        stem = stem[:-3] if stem.endswith(".rs") else stem
        stem = stem.replace("/mod", "")
        mod = stem.replace("/", ".")
        return (
            ep["frontend"],
            ep["kind_hint"] if "kind_hint" in ep else ("read" if ep["method"] in READ_METHODS else "write"),
            f"auto.{ep['frontend']}.{mod}.{ep['handler']}",
        )
    slug = re.sub(r"[^A-Za-z0-9]+", "_", ep["path"]).strip("_").lower()
    return (
        ep["frontend"],
        "read" if ep["method"] in READ_METHODS else "write",
        f"auto.{ep['frontend']}.{ep['method'].lower()}.{slug}",
    )


def kind_for(ep):
    return "read" if ep["method"] in READ_METHODS else "write"


def auto_record_for(ep):
    frontend, kind, aid = auto_group_key(ep)
    module = ep["route_file"][len("crates/api/src/"):].split("/")[0]
    if module.endswith(".rs"):
        module = module[:-3]
    return {
        "id": aid,
        "aggregate": module,
        "action": ep["handler"] or ep["method"].lower(),
        "kind": kind,
        "family": None,
        "frontends": [frontend],
        "in_scope": False,
        "state": "inventoried",
        "origin": "auto",
        "handler_files": [],
        "endpoints": [],
    }


def new_definition_record(defn, kind, origin):
    aid, aggregate, action, family, frontends, _ = defn
    return {
        "id": aid,
        "aggregate": aggregate,
        "action": action,
        "kind": kind,
        "family": family,
        "frontends": list(frontends),
        "in_scope": len(frontends) >= 2,
        "state": "inventoried",
        "origin": origin,
        "handler_files": [],
        "endpoints": [],
    }


def refresh_record_derived(record):
    eps = record.get("endpoints", [])
    eps.sort(key=lambda e: (e.get("frontend", ""), e.get("method", ""), e.get("path", "")))
    record["endpoints"] = eps
    files = sorted({e["handler_file"] for e in eps if e.get("handler_file")})
    record["handler_files"] = files
    if not eps and record.get("origin") in ("auto", "module"):
        return False
    return True


def record_for_endpoint(ep):
    """Return the record id and record skeleton for a leftover endpoint."""
    module = ep["route_file"][len("crates/api/src/"):].split("/")[0]
    if module.endswith(".rs"):
        module = module[:-3]
    kind = kind_for(ep)
    frontend = ep["frontend"]
    if module in CURATED_MODULES:
        hf = ep.get("handler_file") or ""
        stem = hf[len("crates/api/src/"):] if hf.startswith("crates/api/src/") else hf
        if stem.startswith(module + "/"):
            stem = stem[len(module) + 1:]
        stem = stem[:-3] if stem.endswith(".rs") else stem
        stem = stem.replace("/mod", "").strip("/").replace("/", ".")
        handler = ep.get("handler") or ep["method"].lower()
        aggr_action = f"{stem}.{handler}" if stem else handler
        aid = f"{module}.{aggr_action}"
        return aid, {
            "id": aid,
            "aggregate": module,
            "action": aggr_action,
            "kind": kind,
            "family": None,
            "frontends": [frontend],
            "in_scope": False,
            "state": "inventoried",
            "origin": "module",
            "handler_files": [],
            "endpoints": [],
        }
    rec = auto_record_for(ep)
    return rec["id"], rec


def definition_records_from_routes(parsed, include_seeds=True):
    """Build fresh seed/curated records for selectors that match parsed routes."""
    by_norm = defaultdict(list)
    for ep in parsed:
        by_norm[(ep["frontend"], ep["method"], normalize_path(ep["path"]))].append(ep)
    claimed = set()
    records = []
    defs = []
    if include_seeds:
        defs.extend((defn, "write", "seed") for defn in SEED_ACTIONS)
    defs.extend((defn, "read", "curated") for defn in CURATED_READS)
    for defn, kind, origin in defs:
        aid, aggregate, action, family, frontends, selectors = defn
        matched = []
        for sel in selectors:
            key = parse_selector(sel)
            for ep in by_norm.get(key, []):
                idx = id(ep)
                if idx in claimed:
                    raise ParseError(
                        f"action {aid} selector {sel} also matches an endpoint "
                        "claimed by another action"
                    )
                claimed.add(idx)
                matched.append(ep)
        if not matched:
            continue
        rec = new_definition_record(defn, kind, origin)
        rec["endpoints"] = [dict(ep) for ep in matched]
        records.append(rec)
    return records, claimed


# ---------------------------------------------------------------------------
# Catalogue build / emit / check


def load_catalogue(root):
    path = root / CATALOGUE_REL
    if not path.is_file():
        return None
    try:
        data = json.loads(path.read_text())
    except json.JSONDecodeError as exc:
        raise ParseError(f"{path}: invalid JSON: {exc}") from exc
    if not isinstance(data, dict) or not isinstance(data.get("actions"), list):
        raise ParseError(f"{path}: expected an object with an actions array")
    return data


def build_catalogue(root, existing=None, include_seeds=True):
    parsed, dynamic, diagnostics = parse_routes(root)
    records, claimed = definition_records_from_routes(parsed, include_seeds=include_seeds)
    leftover = [ep for ep in parsed if id(ep) not in claimed]
    # Group leftover routes. A curated module gets stable module.action
    # records; other modules keep provisional auto records.
    prepared = []
    base_kinds = defaultdict(set)
    for ep in leftover:
        aid, rec = record_for_endpoint(ep)
        if rec.get("origin") == "module":
            base_kinds[aid].add(rec["kind"])
        prepared.append((aid, rec, ep))
    by_id = {r["id"]: r for r in records}
    for aid, rec_template, ep in prepared:
        if rec_template.get("origin") == "module" and len(base_kinds[aid]) > 1:
            rec_template = dict(rec_template)
            rec_template["id"] = f"{aid}.{rec_template['kind']}"
            rec_template["action"] = f"{rec_template['action']}.{rec_template['kind']}"
            aid = rec_template["id"]
        rec = by_id.get(aid)
        if rec is None:
            rec = rec_template
            records.append(rec)
            by_id[aid] = rec
        rec["endpoints"].append(dict(ep))
    records = [r for r in records if refresh_record_derived(r)]
    if existing is not None:
        old_by_id = {
            r.get("id"): r
            for r in existing.get("actions", [])
            if isinstance(r, dict) and r.get("id")
        }
        old_eps_exact = {}
        old_eps_norm = {}
        for old in existing.get("actions", []):
            if not isinstance(old, dict):
                continue
            for ep in old.get("endpoints", []):
                if ep.get("test_files"):
                    old_eps_exact.setdefault(endpoint_key(ep), ep["test_files"])
                    old_eps_norm.setdefault(endpoint_norm_key(ep), ep["test_files"])
        metadata_fields = (
            "aggregate", "action", "kind", "family", "frontends",
            "in_scope", "state", "origin",
        )
        for rec in records:
            old = old_by_id.get(rec["id"])
            if old is not None:
                for field in metadata_fields:
                    if field in old:
                        rec[field] = old[field]
            for ep in rec.get("endpoints", []):
                files = (
                    old_eps_exact.get(endpoint_key(ep))
                    or old_eps_norm.get(endpoint_norm_key(ep))
                )
                if files:
                    ep["test_files"] = list(files)
    # Only actions that own at least one route remain in a fresh
    # catalogue; actions with no routes are not real actions here.
    records.sort(key=lambda r: r["id"])
    return {
        "schema": SCHEMA_VERSION,
        "actions": records,
    }, parsed, dynamic, diagnostics


def find_uncovered(catalogue, parsed):
    covered = set()
    owners = {}
    duplicates = []
    errors = []
    for rec in catalogue.get("actions", []):
        if not isinstance(rec, dict):
            errors.append("catalogue action entry is not an object")
            continue
        aid = rec.get("id")
        if not aid:
            errors.append("catalogue action without an id")
            continue
        if aid in owners:
            errors.append(f"duplicate action id {aid!r}")
        owners[aid] = rec
        state = rec.get("state")
        if state not in STATES:
            errors.append(f"{aid}: unknown state {state!r}")
        for fe in rec.get("frontends", []):
            if fe not in FRONTENDS:
                errors.append(f"{aid}: unknown frontend {fe!r}")
        for ep in rec.get("endpoints", []):
            key = endpoint_key(ep)
            if key in covered:
                duplicates.append(key)
            covered.add(key)
    uncovered = []
    for ep in parsed:
        key = endpoint_key(ep)
        if key not in covered:
            uncovered.append(ep)
    return uncovered, duplicates, errors


def totals(catalogue):
    actions = catalogue.get("actions", [])
    by_kind = defaultdict(int)
    by_state = defaultdict(int)
    by_frontend = defaultdict(int)
    in_scope = 0
    in_scope_by_kind = defaultdict(int)
    endpoints = 0
    for rec in actions:
        kind = rec.get("kind", "write")
        by_kind[kind] += 1
        by_state[rec.get("state", "?")] += 1
        endpoints += len(rec.get("endpoints", []))
        for fe in rec.get("frontends", []):
            by_frontend[fe] += 1
        if rec.get("in_scope"):
            in_scope += 1
            in_scope_by_kind[kind] += 1
    return {
        "actions": len(actions),
        "in_scope": in_scope,
        "out_of_scope": len(actions) - in_scope,
        "kind": dict(by_kind),
        "in_scope_by_kind": dict(in_scope_by_kind),
        "state": dict(by_state),
        "frontends": dict(by_frontend),
        "endpoints": endpoints,
    }


def family_handler_files(catalogue):
    out = defaultdict(set)
    for rec in catalogue.get("actions", []):
        fam = rec.get("family")
        if not fam:
            continue
        for path in rec.get("handler_files", []):
            out[fam].add(path)
        # Include endpoint handler files even if handler_files was stale.
        for ep in rec.get("endpoints", []):
            if ep.get("handler_file"):
                out[fam].add(ep["handler_file"])
    return {fam: sorted(paths) for fam, paths in sorted(out.items())}


# ---------------------------------------------------------------------------
# Markdown render


def render_markdown(catalogue):
    t = totals(catalogue)
    lines = []
    lines.append("# Action catalogue")
    lines.append("")
    lines.append("Generated by `scripts/action_catalogue.py` from the `.route(...)`")
    lines.append("registrations under `crates/api/src`. Edit action metadata in")
    lines.append("`catalogue.json`, then run `--emit` to refresh routes, line ranges and")
    lines.append("this file.")
    lines.append("")
    lines.append("## Totals")
    lines.append("")
    lines.append(f"- Actions: {t['actions']}")
    lines.append(
        f"- In scope: {t['in_scope']} (write: {t['in_scope_by_kind'].get('write', 0)}, "
        f"read: {t['in_scope_by_kind'].get('read', 0)})"
    )
    lines.append(f"- Out of scope: {t['out_of_scope']}")
    lines.append(f"- Endpoints: {t['endpoints']}")
    frontend_txt = ", ".join(f"{k}: {v}" for k, v in sorted(t["frontends"].items()))
    lines.append(f"- Actions per frontend: {frontend_txt or 'none'}")
    state_txt = ", ".join(f"{k}: {v}" for k, v in sorted(t["state"].items()))
    lines.append(f"- States: {state_txt or 'none'}")
    lines.append("")
    lines.append("## Actions")
    lines.append("")
    lines.append(
        "| Action | Kind | Family | Frontends | Scope | State | Endpoints |"
    )
    lines.append("| --- | --- | --- | --- | --- | --- | --- |")
    for rec in sorted(catalogue.get("actions", []), key=lambda r: r.get("id", "")):
        eps = []
        for ep in rec.get("endpoints", []):
            h = ep.get("handler") or "?"
            hf = ep.get("handler_file") or "?"
            rng = ep.get("handler_line_range")
            loc = f"{hf}:{rng[0]}-{rng[1]}" if rng else hf
            eps.append(
                f"`{ep.get('frontend')} {ep.get('method')} {ep.get('path')}` "
                f"-> `{h}` ({loc})"
            )
        eps_txt = "<br>".join(eps) if eps else "-"
        handler_txt = ", ".join(f"`{p}`" for p in rec.get("handler_files", [])) or "-"
        lines.append(
            "| `{id}` | {kind} | {family} | {frontends} | {scope} | {state} | "
            "{eps} |".format(
                id=rec.get("id", ""),
                kind=rec.get("kind", ""),
                family=rec.get("family") or "-",
                frontends=", ".join(rec.get("frontends", [])) or "-",
                scope="in" if rec.get("in_scope") else "out",
                state=rec.get("state", ""),
                eps=eps_txt,
            )
        )
    lines.append("")
    lines.append("## Handler files by family")
    lines.append("")
    fam = family_handler_files(catalogue)
    if fam:
        for family, paths in fam.items():
            lines.append(f"### {family}")
            lines.append("")
            for path in paths:
                lines.append(f"- `{path}`")
            lines.append("")
    else:
        lines.append("No family is assigned yet.")
        lines.append("")
    return "\n".join(lines).rstrip() + "\n"


# ---------------------------------------------------------------------------
# CLI actions


def write_outputs(root, catalogue):
    json_path = root / CATALOGUE_REL
    md_path = root / MARKDOWN_REL
    json_path.parent.mkdir(parents=True, exist_ok=True)
    json_path.write_text(json.dumps(catalogue, indent=2, sort_keys=False) + "\n")
    md_path.write_text(render_markdown(catalogue))


def summary_line(catalogue, parsed, dynamic, diagnostics):
    t = totals(catalogue)
    read_in = t["in_scope_by_kind"].get("read", 0)
    write_in = t["in_scope_by_kind"].get("write", 0)
    return (
        f"action_catalogue actions={t['actions']} in_scope={t['in_scope']} "
        f"out_of_scope={t['out_of_scope']} write_in_scope={write_in} "
        f"read_in_scope={read_in} endpoints={len(parsed)} "
        f"dynamic_routes={len(dynamic)} diagnostics={len(diagnostics)}"
    )


def cmd_emit(root, reset=False, no_seeds=False):
    existing = None if reset else load_catalogue(root)
    catalogue, parsed, dynamic, diagnostics = build_catalogue(
        root, existing=existing, include_seeds=not no_seeds
    )
    if diagnostics:
        for line in diagnostics:
            print(f"warning: {line}", file=sys.stderr)
    write_outputs(root, catalogue)
    print(summary_line(catalogue, parsed, dynamic, diagnostics))
    print(f"wrote {CATALOGUE_REL.as_posix()} and {MARKDOWN_REL.as_posix()}")
    return 0


def cmd_check(root):
    catalogue = load_catalogue(root)
    if catalogue is None:
        print(f"action_catalogue: missing {CATALOGUE_REL.as_posix()}", file=sys.stderr)
        return 1
    parsed, dynamic, diagnostics = parse_routes(root)
    uncovered, duplicates, errors = find_uncovered(catalogue, parsed)
    failed = False
    for line in diagnostics:
        print(f"action_catalogue: unresolved handler: {line}", file=sys.stderr)
        failed = True
    for aid in errors:
        print(f"action_catalogue: {aid}", file=sys.stderr)
        failed = True
    for key in sorted(set(duplicates)):
        print(f"action_catalogue: duplicate endpoint record {key}", file=sys.stderr)
        failed = True
    for ep in uncovered:
        print(
            "action_catalogue: route has no record: "
            f"{ep['frontend']} {ep['method']} {ep['path']} "
            f"({ep['route_file']}:{ep['route_line']})",
            file=sys.stderr,
        )
        failed = True
    print(summary_line(catalogue, parsed, dynamic, diagnostics))
    if failed:
        print(
            f"action_catalogue: FAILED ({len(uncovered)} uncovered route(s))",
            file=sys.stderr,
        )
        return 1
    print("action_catalogue: ok")
    return 0


def cmd_family(root, family):
    catalogue = load_catalogue(root)
    if catalogue is None:
        print(f"action_catalogue: missing {CATALOGUE_REL.as_posix()}", file=sys.stderr)
        return 1
    recs = [
        r for r in catalogue.get("actions", [])
        if r.get("family") == family
    ]
    recs.sort(key=lambda r: r.get("id", ""))
    print(f"family: {family}")
    print(f"actions: {len(recs)}")
    files = sorted({
        f
        for r in recs
        for f in r.get("handler_files", [])
    })
    print("handler files:")
    for f in files:
        print(f"  {f}")
    for rec in recs:
        print("")
        print(
            f"{rec['id']} [{rec.get('kind')}, state={rec.get('state')}, "
            f"in_scope={str(rec.get('in_scope')).lower()}, "
            f"frontends={','.join(rec.get('frontends', []))}]"
        )
        for ep in rec.get("endpoints", []):
            rng = ep.get("handler_line_range")
            loc = f"{ep.get('handler_file')}:{rng[0]}-{rng[1]}" if rng else str(ep.get("handler_file"))
            print(
                f"  {ep.get('frontend')} {ep.get('method')} {ep.get('path')} -> "
                f"{ep.get('handler')} ({loc}) suite={ep.get('contract_suite')}"
            )
    return 0


def cmd_report(root):
    catalogue = load_catalogue(root)
    if catalogue is None:
        print(f"action_catalogue: missing {CATALOGUE_REL.as_posix()}", file=sys.stderr)
        return 1
    parsed, dynamic, diagnostics = parse_routes(root)
    print(summary_line(catalogue, parsed, dynamic, diagnostics))
    t = totals(catalogue)
    print(f"in_scope_write_actions={t['in_scope_by_kind'].get('write', 0)}")
    print(f"in_scope_read_actions={t['in_scope_by_kind'].get('read', 0)}")
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--emit", action="store_true", help="write catalogue.json and catalogue.md")
    group.add_argument("--check", action="store_true", help="fail if a route has no record")
    group.add_argument("--family", metavar="FAMILY", help="print one family's actions")
    group.add_argument("--report", action="store_true", help="print catalogue totals")
    parser.add_argument("--root", default=str(DEFAULT_ROOT), help="rust-api directory")
    parser.add_argument("--reset", action="store_true", help="ignore existing catalogue.json when emitting")
    parser.add_argument("--no-seeds", action="store_true", help="do not seed the 77 write actions")
    args = parser.parse_args(argv)
    root = Path(args.root).resolve()
    try:
        if args.emit:
            return cmd_emit(root, reset=args.reset, no_seeds=args.no_seeds)
        if args.check:
            return cmd_check(root)
        if args.family:
            return cmd_family(root, args.family)
        if args.report:
            return cmd_report(root)
    except ParseError as exc:
        print(f"action_catalogue: {exc}", file=sys.stderr)
        return 1
    return 1


SEED_ACTIONS = [
    ('issue.create', 'issue', 'create', 'issue', ['web', 'v1', 'mcp'], [
        "web POST /api/workspaces/{}/projects/{}/issues/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/issues/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/work-items/",
    ]),
    ('issue.update', 'issue', 'update', 'issue', ['web', 'v1', 'mcp'], [
        "web PUT /api/workspaces/{}/projects/{}/issues/{}/",
        "web PATCH /api/workspaces/{}/projects/{}/issues/{}/",
        "v1 PATCH /api/v1/workspaces/{}/projects/{}/issues/{}/",
        "v1 PATCH /api/v1/workspaces/{}/projects/{}/work-items/{}/",
    ]),
    ('issue.move', 'issue', 'move', 'issue', ['web', 'v1', 'mcp'], [
        "web POST /api/workspaces/{}/projects/{}/work-items/{}/move/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/work-items/{}/move/",
    ]),
    ('comment.create', 'comment', 'create', 'comment', ['web', 'v1', 'mcp'], [
        "web POST /api/workspaces/{}/projects/{}/issues/{}/comments/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/issues/{}/comments/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/work-items/{}/comments/",
    ]),
    ('comment.update', 'comment', 'update', 'comment', ['web', 'v1', 'mcp'], [
        "web PUT /api/workspaces/{}/projects/{}/issues/{}/comments/{}/",
        "web PATCH /api/workspaces/{}/projects/{}/issues/{}/comments/{}/",
        "v1 PATCH /api/v1/workspaces/{}/projects/{}/issues/{}/comments/{}/",
        "v1 PATCH /api/v1/workspaces/{}/projects/{}/work-items/{}/comments/{}/",
    ]),
    ('relation.add', 'relation', 'add', 'relation', ['web', 'v1', 'mcp'], [
        "web POST /api/workspaces/{}/projects/{}/issues/{}/issue-relation/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/work-items/{}/relations/relate/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/work-items/{}/relations/",
    ]),
    ('relation.remove', 'relation', 'remove', 'relation', ['web', 'v1', 'mcp'], [
        "web POST /api/workspaces/{}/projects/{}/issues/{}/remove-relation/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/work-items/{}/relations/unrelate/",
    ]),
    ('pr_link.attach', 'pr_link', 'attach', 'pr_link', ['web', 'v1', 'mcp'], [
        "web POST /api/workspaces/{}/projects/{}/issues/{}/github-pull-requests/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/work-items/{}/github/pull-requests/",
    ]),
    ('scheduler.create', 'scheduler', 'create', 'scheduler', ['web', 'v1', 'mcp'], [
        "web POST /api/workspaces/{}/schedulers/",
        "v1 POST /api/v1/workspaces/{}/schedulers/",
    ]),
    ('scheduler.patch', 'scheduler', 'patch', 'scheduler', ['web', 'v1', 'mcp'], [
        "web PATCH /api/workspaces/{}/schedulers/{}/",
        "v1 PATCH /api/v1/workspaces/{}/schedulers/{}/",
    ]),
    ('scheduler.delete', 'scheduler', 'delete', 'scheduler', ['web', 'v1', 'mcp'], [
        "web DELETE /api/workspaces/{}/schedulers/{}/",
        "v1 DELETE /api/v1/workspaces/{}/schedulers/{}/",
    ]),
    ('scheduler_binding.install', 'scheduler_binding', 'install', 'scheduler', ['web', 'v1', 'mcp'], [
        "web POST /api/workspaces/{}/projects/{}/scheduler-bindings/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/schedulers/",
    ]),
    ('scheduler_binding.patch', 'scheduler_binding', 'patch', 'scheduler', ['web', 'v1', 'mcp'], [
        "web PATCH /api/workspaces/{}/projects/{}/scheduler-bindings/{}/",
        "v1 PATCH /api/v1/workspaces/{}/projects/{}/schedulers/{}/binding/",
    ]),
    ('scheduler_binding.uninstall', 'scheduler_binding', 'uninstall', 'scheduler', ['web', 'v1', 'mcp'], [
        "web DELETE /api/workspaces/{}/projects/{}/scheduler-bindings/{}/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/schedulers/{}/binding/",
    ]),
    ('workpad.update', 'workpad', 'update', 'workpad', ['v1', 'mcp'], [
        "v1 PATCH /api/v1/workspaces/{}/projects/{}/work-items/{}/workpad/",
    ]),
    ('scheduler.run_now', 'scheduler', 'run_now', 'scheduler', ['v1', 'mcp'], [
        "v1 POST /api/v1/workspaces/{}/projects/{}/schedulers/{}/run-now/",
    ]),
    ('issue.delete', 'issue', 'delete', 'issue', ['web', 'v1'], [
        "web DELETE /api/workspaces/{}/projects/{}/issues/{}/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/issues/{}/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/work-items/{}/",
    ]),
    ('comment.delete', 'comment', 'delete', 'comment', ['web', 'v1'], [
        "web DELETE /api/workspaces/{}/projects/{}/issues/{}/comments/{}/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/issues/{}/comments/{}/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/work-items/{}/comments/{}/",
    ]),
    ('issue_link.create', 'issue_link', 'create', 'issue_link', ['web', 'v1'], [
        "web POST /api/workspaces/{}/projects/{}/issues/{}/issue-links/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/issues/{}/links/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/work-items/{}/links/",
    ]),
    ('issue_link.update', 'issue_link', 'update', 'issue_link', ['web', 'v1'], [
        "web PUT /api/workspaces/{}/projects/{}/issues/{}/issue-links/{}/",
        "web PATCH /api/workspaces/{}/projects/{}/issues/{}/issue-links/{}/",
        "v1 PATCH /api/v1/workspaces/{}/projects/{}/issues/{}/links/{}/",
        "v1 PATCH /api/v1/workspaces/{}/projects/{}/work-items/{}/links/{}/",
    ]),
    ('issue_link.delete', 'issue_link', 'delete', 'issue_link', ['web', 'v1'], [
        "web DELETE /api/workspaces/{}/projects/{}/issues/{}/issue-links/{}/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/issues/{}/links/{}/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/work-items/{}/links/{}/",
    ]),
    ('pr_link.detach', 'pr_link', 'detach', 'pr_link', ['web', 'v1'], [
        "web DELETE /api/workspaces/{}/projects/{}/issues/{}/github-pull-requests/{}/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/work-items/{}/github/pull-requests/{}/",
    ]),
    ('code_review_link.create', 'code_review_link', 'create', 'code_review_link', ['web', 'v1'], [
        "web POST /api/workspaces/{}/projects/{}/issues/{}/code-reviews/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/work-items/{}/code-reviews/",
    ]),
    ('code_review_link.delete', 'code_review_link', 'delete', 'code_review_link', ['web', 'v1'], [
        "web DELETE /api/workspaces/{}/projects/{}/issues/{}/code-reviews/{}/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/work-items/{}/code-reviews/{}/",
    ]),
    ('label.create', 'label', 'create', 'label', ['web', 'v1'], [
        "web POST /api/workspaces/{}/projects/{}/issue-labels/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/labels/",
    ]),
    ('label.update', 'label', 'update', 'label', ['web', 'v1'], [
        "web PUT /api/workspaces/{}/projects/{}/issue-labels/{}/",
        "web PATCH /api/workspaces/{}/projects/{}/issue-labels/{}/",
        "v1 PATCH /api/v1/workspaces/{}/projects/{}/labels/{}/",
    ]),
    ('label.delete', 'label', 'delete', 'label', ['web', 'v1'], [
        "web DELETE /api/workspaces/{}/projects/{}/issue-labels/{}/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/labels/{}/",
    ]),
    ('attachment.create', 'attachment', 'create', 'attachment', ['web', 'v1'], [
        "web POST /api/workspaces/{}/projects/{}/issues/{}/issue-attachments/",
        "web POST /api/assets/v2/workspaces/{}/projects/{}/issues/{}/attachments/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/issues/{}/issue-attachments/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/work-items/{}/attachments/",
    ]),
    ('attachment.patch', 'attachment', 'patch', 'attachment', ['web', 'v1'], [
        "web PATCH /api/assets/v2/workspaces/{}/projects/{}/issues/{}/attachments/{}/",
        "v1 PATCH /api/v1/workspaces/{}/projects/{}/issues/{}/issue-attachments/{}/",
        "v1 PATCH /api/v1/workspaces/{}/projects/{}/work-items/{}/attachments/{}/",
    ]),
    ('attachment.delete', 'attachment', 'delete', 'attachment', ['web', 'v1'], [
        "web DELETE /api/workspaces/{}/projects/{}/issues/{}/issue-attachments/{}/",
        "web DELETE /api/assets/v2/workspaces/{}/projects/{}/issues/{}/attachments/{}/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/issues/{}/issue-attachments/{}/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/work-items/{}/attachments/{}/",
    ]),
    ('state.create', 'state', 'create', 'state', ['web', 'v1'], [
        "web POST /api/workspaces/{}/projects/{}/states/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/states/",
    ]),
    ('state.update', 'state', 'update', 'state', ['web', 'v1'], [
        "web PATCH /api/workspaces/{}/projects/{}/states/{}/",
        "v1 PATCH /api/v1/workspaces/{}/projects/{}/states/{}/",
    ]),
    ('state.delete', 'state', 'delete', 'state', ['web', 'v1'], [
        "web DELETE /api/workspaces/{}/projects/{}/states/{}/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/states/{}/",
    ]),
    ('project.create', 'project', 'create', 'project', ['web', 'v1'], [
        "web POST /api/workspaces/{}/projects/",
        "v1 POST /api/v1/workspaces/{}/projects/",
    ]),
    ('project.update', 'project', 'update', 'project', ['web', 'v1'], [
        "web PUT /api/workspaces/{}/projects/{}/",
        "web PATCH /api/workspaces/{}/projects/{}/",
        "v1 PATCH /api/v1/workspaces/{}/projects/{}/",
    ]),
    ('project.delete', 'project', 'delete', 'project', ['web', 'v1'], [
        "web DELETE /api/workspaces/{}/projects/{}/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/",
    ]),
    ('project.archive', 'project', 'archive', 'project', ['web', 'v1'], [
        "web POST /api/workspaces/{}/projects/{}/archive/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/archive/",
    ]),
    ('project.unarchive', 'project', 'unarchive', 'project', ['web', 'v1'], [
        "web DELETE /api/workspaces/{}/projects/{}/archive/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/archive/",
    ]),
    ('project_member.add', 'project_member', 'add', 'project_member', ['web', 'v1'], [
        "web POST /api/workspaces/{}/projects/{}/members/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/members/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/project-members/",
    ]),
    ('project_member.update', 'project_member', 'update', 'project_member', ['web', 'v1'], [
        "web PATCH /api/workspaces/{}/projects/{}/members/{}/",
        "v1 PATCH /api/v1/workspaces/{}/projects/{}/members/{}/",
        "v1 PATCH /api/v1/workspaces/{}/projects/{}/project-members/{}/",
    ]),
    ('project_member.remove', 'project_member', 'remove', 'project_member', ['web', 'v1'], [
        "web DELETE /api/workspaces/{}/projects/{}/members/{}/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/members/{}/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/project-members/{}/",
    ]),
    ('workspace_invitation.create', 'workspace_invitation', 'create', 'workspace_invitation', ['web', 'v1'], [
        "web POST /api/workspaces/{}/invitations/",
        "v1 POST /api/v1/workspaces/{}/invitations/",
    ]),
    ('workspace_invitation.update', 'workspace_invitation', 'update', 'workspace_invitation', ['web', 'v1'], [
        "web PATCH /api/workspaces/{}/invitations/{}/",
        "v1 PATCH /api/v1/workspaces/{}/invitations/{}/",
    ]),
    ('workspace_invitation.delete', 'workspace_invitation', 'delete', 'workspace_invitation', ['web', 'v1'], [
        "web DELETE /api/workspaces/{}/invitations/{}/",
        "v1 DELETE /api/v1/workspaces/{}/invitations/{}/",
    ]),
    ('cycle.create', 'cycle', 'create', 'cycle', ['web', 'v1'], [
        "web POST /api/workspaces/{}/projects/{}/cycles/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/cycles/",
    ]),
    ('cycle.update', 'cycle', 'update', 'cycle', ['web', 'v1'], [
        "web PATCH /api/workspaces/{}/projects/{}/cycles/{}/",
        "v1 PATCH /api/v1/workspaces/{}/projects/{}/cycles/{}/",
    ]),
    ('cycle.delete', 'cycle', 'delete', 'cycle', ['web', 'v1'], [
        "web DELETE /api/workspaces/{}/projects/{}/cycles/{}/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/cycles/{}/",
    ]),
    ('cycle.archive', 'cycle', 'archive', 'cycle', ['web', 'v1'], [
        "web POST /api/workspaces/{}/projects/{}/cycles/{}/archive/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/cycles/{}/archive/",
    ]),
    ('cycle.unarchive', 'cycle', 'unarchive', 'cycle', ['web', 'v1'], [
        "web DELETE /api/workspaces/{}/projects/{}/cycles/{}/archive/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/archived-cycles/{}/unarchive/",
    ]),
    ('cycle.add_issues', 'cycle', 'add_issues', 'cycle', ['web', 'v1'], [
        "web POST /api/workspaces/{}/projects/{}/cycles/{}/cycle-issues/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/cycles/{}/cycle-issues/",
    ]),
    ('cycle.remove_issue', 'cycle', 'remove_issue', 'cycle', ['web', 'v1'], [
        "web DELETE /api/workspaces/{}/projects/{}/cycles/{}/cycle-issues/{}/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/cycles/{}/cycle-issues/{}/",
    ]),
    ('cycle.transfer', 'cycle', 'transfer', 'cycle', ['web', 'v1'], [
        "web POST /api/workspaces/{}/projects/{}/cycles/{}/transfer-issues/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/cycles/{}/transfer-issues/",
    ]),
    ('module.create', 'module', 'create', 'module', ['web', 'v1'], [
        "web POST /api/workspaces/{}/projects/{}/modules/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/modules/",
    ]),
    ('module.update', 'module', 'update', 'module', ['web', 'v1'], [
        "web PUT /api/workspaces/{}/projects/{}/modules/{}/",
        "web PATCH /api/workspaces/{}/projects/{}/modules/{}/",
        "v1 PATCH /api/v1/workspaces/{}/projects/{}/modules/{}/",
    ]),
    ('module.delete', 'module', 'delete', 'module', ['web', 'v1'], [
        "web DELETE /api/workspaces/{}/projects/{}/modules/{}/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/modules/{}/",
    ]),
    ('module.archive', 'module', 'archive', 'module', ['web', 'v1'], [
        "web POST /api/workspaces/{}/projects/{}/modules/{}/archive/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/modules/{}/archive/",
    ]),
    ('module.unarchive', 'module', 'unarchive', 'module', ['web', 'v1'], [
        "web DELETE /api/workspaces/{}/projects/{}/modules/{}/archive/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/archived-modules/{}/unarchive/",
    ]),
    ('module.add_issues', 'module', 'add_issues', 'module', ['web', 'v1'], [
        "web POST /api/workspaces/{}/projects/{}/modules/{}/issues/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/modules/{}/module-issues/",
    ]),
    ('module.remove_issue', 'module', 'remove_issue', 'module', ['web', 'v1'], [
        "web DELETE /api/workspaces/{}/projects/{}/modules/{}/issues/{}/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/modules/{}/module-issues/{}/",
    ]),
    ('page.create', 'page', 'create', 'page', ['web', 'v1'], [
        "web POST /api/workspaces/{}/projects/{}/pages/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/pages/",
    ]),
    ('page.update', 'page', 'update', 'page', ['web', 'v1'], [
        "web PATCH /api/workspaces/{}/projects/{}/pages/{}/",
        "v1 PATCH /api/v1/workspaces/{}/projects/{}/pages/{}/",
    ]),
    ('page.archive', 'page', 'archive', 'page', ['web', 'v1'], [
        "web POST /api/workspaces/{}/projects/{}/pages/{}/archive/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/pages/{}/archive/",
    ]),
    ('page.unarchive', 'page', 'unarchive', 'page', ['web', 'v1'], [
        "web DELETE /api/workspaces/{}/projects/{}/pages/{}/archive/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/pages/{}/archive/",
    ]),
    ('page.move', 'page', 'move', 'page', ['web', 'v1'], [
        "web POST /api/workspaces/{}/projects/{}/pages/{}/move/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/pages/{}/move/",
    ]),
    ('user_asset.create', 'user_asset', 'create', 'asset', ['web', 'v1'], [
        "web POST /api/assets/v2/user-assets/",
        "web POST /api/users/file-assets/",
        "v1 POST /api/v1/assets/user-assets/",
        "v1 POST /api/v1/assets/user-assets/server/",
    ]),
    ('user_asset.patch', 'user_asset', 'patch', 'asset', ['web', 'v1'], [
        "web PATCH /api/assets/v2/user-assets/{}/",
        "v1 PATCH /api/v1/assets/user-assets/{}/",
        "v1 PATCH /api/v1/assets/user-assets/{}/server/",
    ]),
    ('user_asset.delete', 'user_asset', 'delete', 'asset', ['web', 'v1'], [
        "web DELETE /api/assets/v2/user-assets/{}/",
        "web DELETE /api/users/file-assets/{}/",
        "v1 DELETE /api/v1/assets/user-assets/{}/",
        "v1 DELETE /api/v1/assets/user-assets/{}/server/",
    ]),
    ('workspace_asset.create', 'workspace_asset', 'create', 'asset', ['web', 'v1'], [
        "web POST /api/assets/v2/workspaces/{}/",
        "web POST /api/workspaces/{}/file-assets/",
        "v1 POST /api/v1/workspaces/{}/assets/",
    ]),
    ('workspace_asset.patch', 'workspace_asset', 'patch', 'asset', ['web', 'v1'], [
        "web PATCH /api/assets/v2/workspaces/{}/{}/",
        "v1 PATCH /api/v1/workspaces/{}/assets/{}/",
    ]),
    ('sticky.create', 'sticky', 'create', 'sticky', ['web', 'v1'], [
        "web POST /api/workspaces/{}/stickies/",
        "v1 POST /api/v1/workspaces/{}/stickies/",
    ]),
    ('sticky.update', 'sticky', 'update', 'sticky', ['web', 'v1'], [
        "web PATCH /api/workspaces/{}/stickies/{}/",
        "v1 PATCH /api/v1/workspaces/{}/stickies/{}/",
    ]),
    ('sticky.delete', 'sticky', 'delete', 'sticky', ['web', 'v1'], [
        "web DELETE /api/workspaces/{}/stickies/{}/",
        "v1 DELETE /api/v1/workspaces/{}/stickies/{}/",
    ]),
    ('intake_issue.create', 'intake_issue', 'create', 'intake_issue', ['web', 'v1'], [
        "web POST /api/workspaces/{}/projects/{}/intake-issues/",
        "web POST /api/workspaces/{}/projects/{}/inbox-issues/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/intake-issues/",
    ]),
    ('intake_issue.update', 'intake_issue', 'update', 'intake_issue', ['web', 'v1'], [
        "web PATCH /api/workspaces/{}/projects/{}/intake-issues/{}/",
        "web PATCH /api/workspaces/{}/projects/{}/inbox-issues/{}/",
        "v1 PATCH /api/v1/workspaces/{}/projects/{}/intake-issues/{}/",
    ]),
    ('intake_issue.delete', 'intake_issue', 'delete', 'intake_issue', ['web', 'v1'], [
        "web DELETE /api/workspaces/{}/projects/{}/intake-issues/{}/",
        "web DELETE /api/workspaces/{}/projects/{}/inbox-issues/{}/",
        "v1 DELETE /api/v1/workspaces/{}/projects/{}/intake-issues/{}/",
    ]),
    ('runner.delete', 'runner', 'delete', 'runner', ['web', 'v1'], [
        "web DELETE /api/runners/{}/",
        "v1 DELETE /api/v1/runners/{}/",
    ]),
    ('issue.retick', 'issue', 'retick', 'issue', ['web', 'v1'], [
        "web POST /api/runners/re-tick/",
        "v1 POST /api/v1/workspaces/{}/projects/{}/work-items/{}/re-tick/",
    ]),
]


# ---------------------------------------------------------------------------
# Curated module actions (UOP-08). Each web module named in CURATED_MODULES
# has had its routes reviewed: its in-scope reads are listed in CURATED_READS
# (writes beyond the seeds are out of scope), and any remaining out-of-scope
# route of the module becomes a stable module.* record instead of a
# provisional auto record. CURATED_READS entries use the same shape as
# SEED_ACTIONS: id, aggregate, action, family, frontends, selectors.

CURATED_MODULES = {
    "app_analytics",
    "app_assets",
    "app_cycles",
    "app_intake",
    "app_integrations",
    "app_issues",
    "app_modules",
    "app_notifications",
    "app_pages",
    "app_project",
    "app_scheduler",
    "app_views_search",
    "app_workspace",
}

CURATED_READS = [
    ('issue.list', 'issue', 'list', 'issue', ['web', 'v1', 'mcp'], [
        "web GET /api/workspaces/{}/projects/{}/issues/",
        "web GET /api/workspaces/{}/projects/{}/issues/list/",
        "web GET /api/workspaces/{}/projects/{}/issues-detail/",
        "web GET /api/workspaces/{}/projects/{}/v2/issues/",
        "web GET /api/workspaces/{}/issues/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/issues/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/work-items/",
    ]),
    ('issue.get', 'issue', 'get', 'issue', ['web', 'v1', 'mcp'], [
        "web GET /api/workspaces/{}/projects/{}/issues/{}/",
        "web GET /api/workspaces/{}/work-items/{}/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/issues/{}/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/work-items/{}/",
        "v1 GET /api/v1/workspaces/{}/issues/{}/",
        "v1 GET /api/v1/workspaces/{}/work-items/{}/",
    ]),
    ('issue.search', 'issue', 'search', 'issue', ['web', 'v1', 'mcp'], [
        "web GET /api/workspaces/{}/projects/{}/search-issues/",
        "v1 GET /api/v1/workspaces/{}/issues/search/",
        "v1 GET /api/v1/workspaces/{}/work-items/search/",
    ]),
    ('issue.activity_list', 'issue', 'activity_list', 'issue', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/issues/{}/history/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/issues/{}/activities/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/work-items/{}/activities/",
    ]),
    ('comment.list', 'comment', 'list', 'comment', ['web', 'v1', 'mcp'], [
        "web GET /api/workspaces/{}/projects/{}/issues/{}/comments/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/issues/{}/comments/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/work-items/{}/comments/",
    ]),
    ('comment.get', 'comment', 'get', 'comment', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/issues/{}/comments/{}/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/issues/{}/comments/{}/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/work-items/{}/comments/{}/",
    ]),
    ('relation.list', 'relation', 'list', 'relation', ['web', 'v1', 'mcp'], [
        "web GET /api/workspaces/{}/projects/{}/issues/{}/issue-relation/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/work-items/{}/relations/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/work-items/{}/relations/grouped/",
    ]),
    ('workpad.get', 'workpad', 'get', 'workpad', ['v1', 'mcp'], [
        "v1 GET /api/v1/workspaces/{}/projects/{}/work-items/{}/workpad/",
    ]),
    ('pr_link.list', 'pr_link', 'list', 'pr_link', ['web', 'v1', 'mcp'], [
        "web GET /api/workspaces/{}/projects/{}/issues/{}/github-pull-requests/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/work-items/{}/github/pull-requests/",
    ]),
    ('code_review_link.list', 'code_review_link', 'list', 'code_review_link', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/issues/{}/code-reviews/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/work-items/{}/code-reviews/",
    ]),
    ('issue_link.list', 'issue_link', 'list', 'issue_link', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/issues/{}/issue-links/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/issues/{}/links/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/work-items/{}/links/",
    ]),
    ('issue_link.get', 'issue_link', 'get', 'issue_link', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/issues/{}/issue-links/{}/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/issues/{}/links/{}/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/work-items/{}/links/{}/",
    ]),
    ('label.list', 'label', 'list', 'label', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/issue-labels/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/labels/",
    ]),
    ('label.get', 'label', 'get', 'label', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/issue-labels/{}/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/labels/{}/",
    ]),
    ('attachment.list', 'attachment', 'list', 'attachment', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/issues/{}/issue-attachments/",
        "web GET /api/assets/v2/workspaces/{}/projects/{}/issues/{}/attachments/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/issues/{}/issue-attachments/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/work-items/{}/attachments/",
    ]),
    ('attachment.get', 'attachment', 'get', 'attachment', ['web', 'v1'], [
        "web GET /api/assets/v2/workspaces/{}/projects/{}/issues/{}/attachments/{}/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/issues/{}/issue-attachments/{}/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/work-items/{}/attachments/{}/",
    ]),
    ('project.list', 'project', 'list', 'project', ['web', 'v1', 'mcp'], [
        "web GET /api/workspaces/{}/projects/",
        "v1 GET /api/v1/workspaces/{}/projects/",
    ]),
    ('project.get', 'project', 'get', 'project', ['web', 'v1', 'mcp'], [
        "web GET /api/workspaces/{}/projects/{}/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/",
    ]),
    ('state.list', 'state', 'list', 'state', ['web', 'v1', 'mcp'], [
        "web GET /api/workspaces/{}/projects/{}/states/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/states/",
        "v1 TRACE /api/v1/workspaces/{}/projects/{}/states/",
    ]),
    ('state.get', 'state', 'get', 'state', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/states/{}/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/states/{}/",
        "v1 TRACE /api/v1/workspaces/{}/projects/{}/states/{}/",
    ]),
    ('project_member.list', 'project_member', 'list', 'project_member', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/members/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/members/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/project-members/",
    ]),
    ('project_member.get', 'project_member', 'get', 'project_member', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/members/{}/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/members/{}/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/project-members/{}/",
    ]),
    ('cycle.list', 'cycle', 'list', 'cycle', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/cycles/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/cycles/",
    ]),
    ('cycle.get', 'cycle', 'get', 'cycle', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/cycles/{}/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/cycles/{}/",
    ]),
    ('cycle.archived_list', 'cycle', 'archived_list', 'cycle', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/archived-cycles/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/archived-cycles/",
    ]),
    ('cycle.list_issues', 'cycle', 'list_issues', 'cycle', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/cycles/{}/cycle-issues/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/cycles/{}/cycle-issues/",
    ]),
    ('cycle.get_issue', 'cycle', 'get_issue', 'cycle', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/cycles/{}/cycle-issues/{}/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/cycles/{}/cycle-issues/{}/",
    ]),
    ('module.list', 'module', 'list', 'module', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/modules/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/modules/",
    ]),
    ('module.get', 'module', 'get', 'module', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/modules/{}/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/modules/{}/",
    ]),
    ('module.archived_list', 'module', 'archived_list', 'module', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/archived-modules/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/archived-modules/",
    ]),
    ('module.list_issues', 'module', 'list_issues', 'module', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/modules/{}/issues/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/modules/{}/module-issues/",
    ]),
    ('page.list', 'page', 'list', 'page', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/pages/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/pages/",
    ]),
    ('page.get', 'page', 'get', 'page', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/pages/{}/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/pages/{}/",
    ]),
    ('workspace_asset.get', 'workspace_asset', 'get', 'asset', ['web', 'v1'], [
        "web GET /api/assets/v2/workspaces/{}/{}/",
        "web GET /api/workspaces/file-assets/{}/{}/",
        "v1 GET /api/v1/workspaces/{}/assets/{}/",
    ]),
    ('intake_issue.list', 'intake_issue', 'list', 'intake_issue', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/intake-issues/",
        "web GET /api/workspaces/{}/projects/{}/inbox-issues/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/intake-issues/",
    ]),
    ('intake_issue.get', 'intake_issue', 'get', 'intake_issue', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/intake-issues/{}/",
        "web GET /api/workspaces/{}/projects/{}/inbox-issues/{}/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/intake-issues/{}/",
    ]),
    ('scheduler.list', 'scheduler', 'list', 'scheduler', ['web', 'v1', 'mcp'], [
        "web GET /api/workspaces/{}/schedulers/",
        "v1 GET /api/v1/workspaces/{}/schedulers/",
    ]),
    ('scheduler_binding.list', 'scheduler_binding', 'list', 'scheduler', ['web', 'v1'], [
        "web GET /api/workspaces/{}/projects/{}/scheduler-bindings/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/schedulers/",
    ]),
    ('scheduler.get', 'scheduler', 'get', 'scheduler', ['web', 'v1', 'mcp'], [
        "web GET /api/workspaces/{}/schedulers/{}/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/schedulers/{}/",
    ]),
    ('scheduler.runs', 'scheduler', 'runs', 'scheduler', ['web', 'v1', 'mcp'], [
        "web GET /api/workspaces/{}/projects/{}/scheduler-bindings/{}/runs/",
        "v1 GET /api/v1/workspaces/{}/projects/{}/schedulers/{}/runs/",
    ]),
    ('sticky.list', 'sticky', 'list', 'sticky', ['web', 'v1'], [
        "web GET /api/workspaces/{}/stickies/",
        "v1 GET /api/v1/workspaces/{}/stickies/",
    ]),
    ('sticky.get', 'sticky', 'get', 'sticky', ['web', 'v1'], [
        "web GET /api/workspaces/{}/stickies/{}/",
        "v1 GET /api/v1/workspaces/{}/stickies/{}/",
    ]),
    ('workspace_invitation.list', 'workspace_invitation', 'list', 'workspace_invitation', ['web', 'v1'], [
        "web GET /api/workspaces/{}/invitations/",
        "v1 GET /api/v1/workspaces/{}/invitations/",
    ]),
    ('workspace_invitation.get', 'workspace_invitation', 'get', 'workspace_invitation', ['web', 'v1'], [
        "web GET /api/workspaces/{}/invitations/{}/",
        "v1 GET /api/v1/workspaces/{}/invitations/{}/",
    ]),
    ('workspace_member.list', 'workspace_member', 'list', 'project_member', ['web', 'v1'], [
        "web GET /api/workspaces/{}/members/",
        "v1 GET /api/v1/workspaces/{}/members/",
    ]),
    ('user.me', 'user', 'me', 'user', ['web', 'v1', 'mcp'], [
        "web GET /api/users/me/",
        "v1 GET /api/v1/users/me/",
    ]),
    ('workspace.list', 'workspace', 'list', 'workspace', ['web', 'v1'], [
        "web GET /api/users/me/workspaces/",
        "web HEAD /api/users/me/workspaces/",
        "v1 GET /api/v1/auth/workspaces/",
    ]),
    ('runner.list', 'runner', 'list', 'runner', ['web', 'v1'], [
        "web GET /api/runners/",
        "v1 GET /api/v1/workspaces/{}/runners/",
    ]),
    ('runner.list_projects', 'runner', 'list_projects', 'runner', ['web', 'v1'], [
        "web GET /api/runners/projects/",
        "v1 GET /api/v1/runner/projects/",
    ]),
]


if __name__ == "__main__":
    sys.exit(main())
