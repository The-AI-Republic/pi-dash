# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""Owned static assets: email templates + email logos (NEWPIDASH-376).

The Rust binary used to compile its email templates in from the frozen
Django tree (``apps/api/templates/emails/``) and every rendered email
linked logo images at ``{{ current_site }}/static/logos/*`` that nothing
on the Rust stack served. Both now live in the active system:

* ``rust-api/templates/emails/`` — byte-identical copy of the 12 frozen
  templates; the 11 ``include_str!`` embeds and the ``test_email.html``
  unit-test read point here, so the Docker builder needs no ``apps/api``.
* ``apps/web_new/public/static/logos/`` — byte-identical copy of the 5
  frozen logo files; Vite ships ``public/`` at the bundle root, the OSS
  Caddyfiles route ``/static/logos/*`` to the web bundle, and the private
  nginx ``.png`` rule already serves them once the image ships the files.

Static only: no database, no broker, no binary, no daemon. Every case
here reads the checkout and fails — never skips — when the wiring drifts.
"""

import fnmatch
import re
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent.parent.parent
RUST_TEMPLATES = REPO_ROOT / "rust-api" / "templates" / "emails"
FROZEN_TEMPLATES = REPO_ROOT / "apps" / "api" / "templates" / "emails"
PUBLIC_LOGOS = REPO_ROOT / "apps" / "web_new" / "public" / "static" / "logos"
FROZEN_LOGOS = REPO_ROOT / "apps" / "api" / "pi_dash" / "static" / "logos"
CADDY_CE = REPO_ROOT / "apps" / "proxy" / "Caddyfile.ce"
CADDY_AIO = REPO_ROOT / "apps" / "proxy" / "Caddyfile.aio.ce"
WEB_NEW_NGINX = REPO_ROOT / "apps" / "web_new" / "nginx" / "nginx.conf"

# Every file the frozen tree ships: the 11 embedded templates plus the
# test-only `test_email.html`.
EXPECTED_TEMPLATES = sorted(
    p.relative_to(FROZEN_TEMPLATES).as_posix()
    for p in FROZEN_TEMPLATES.rglob("*")
    if p.is_file()
)

EXPECTED_LOGOS = {"Logo.png", "github_32px.png", "website_32px.png", "twitter_32px.png", "linkedin_32px.png"}


def test_vendored_templates_match_frozen_tree():
    assert EXPECTED_TEMPLATES, "frozen template tree is empty"
    vendored = sorted(
        p.relative_to(RUST_TEMPLATES).as_posix()
        for p in RUST_TEMPLATES.rglob("*")
        if p.is_file()
    )
    assert vendored == EXPECTED_TEMPLATES, "vendored template set drifted"
    for rel in EXPECTED_TEMPLATES:
        assert (RUST_TEMPLATES / rel).read_bytes() == (FROZEN_TEMPLATES / rel).read_bytes(), (
            f"{rel} differs from the frozen original"
        )


def test_vendored_logos_match_frozen_files():
    actual = {p.name for p in PUBLIC_LOGOS.glob("*") if p.is_file()}
    assert actual == EXPECTED_LOGOS, "vendored logo set drifted"
    for name in EXPECTED_LOGOS:
        assert (PUBLIC_LOGOS / name).read_bytes() == (FROZEN_LOGOS / name).read_bytes(), (
            f"{name} differs from the frozen original"
        )


def test_every_rendered_logo_url_resolves_to_a_vendored_file():
    refs = set()
    for rel in EXPECTED_TEMPLATES:
        text = (RUST_TEMPLATES / rel).read_text()
        refs.update(
            m.group(1)
            for m in re.finditer(r"\{\{\s*current_site\s*\}\}/static/logos/(\S+?\.png)", text)
        )
    assert refs, "no logo references found in templates"
    assert refs <= EXPECTED_LOGOS, f"templates reference unvendored logos: {refs - EXPECTED_LOGOS}"


# --- Caddy CE effective-route model -------------------------------------
#
# Outside a `route` block Caddy does not use file order. It sorts the
# directives of a site block by the global directive order (`redir` before
# `reverse_proxy`, ...). Among `reverse_proxy` routes it puts single-path
# matchers first, longest (most specific) path first, with `/a/` before
# `/a/*`. A named matcher (`@x`) has no single path, and Caddy gives it no
# reliable order against path routes. The model below follows those rules
# for the directives the CE snippet uses and fails on anything it does not
# model, so a new kind of rule makes the test fail until the model covers it.

# Top-level directives the model understands. `request_body` handles no
# request, so it cannot capture one.
_MODELLED_DIRECTIVES = {"reverse_proxy", "redir", "request_body"}
# Placeholder values used by the shipped deployments (the documented default
# bucket is `uploads`). An unset placeholder with no default becomes a value
# that matches nothing.
_PLACEHOLDER_VALUES = {"BUCKET_NAME": "uploads"}
_NO_MATCH = "\x00unset\x00"


def _expand_placeholders(token):
    def sub(m):
        name, _, default = m.group(1).partition(":")
        return _PLACEHOLDER_VALUES.get(name, default or _NO_MATCH)

    return re.sub(r"\{\$([^}]+)\}", sub, token)


def _snippet_lines(text, name):
    """Top-level lines of the `(name) { ... }` snippet, with nested blocks
    folded into the line that opens them."""
    lines = text.splitlines()
    start = next(i for i, l in enumerate(lines) if l.strip() == f"({name}) {{")
    out, depth = [], 1
    for raw in lines[start + 1 :]:
        line = raw.split("#", 1)[0].strip() if not raw.strip().startswith("#") else ""
        if not line:
            continue
        if depth == 1:
            if line == "}":
                return out
            out.append([line])
        else:
            out[-1].append(line)
        depth += line.count("{") - line.count("}")
    raise AssertionError(f"snippet ({name}) is not closed")


def _caddy_path_match(pattern, path):
    # Caddy path matching ignores case. `fnmatch` lets `*` cross `/`, which
    # can only make a rule match more URLs, never fewer.
    return fnmatch.fnmatchcase(path.lower(), pattern.lower())


def _parse_named_matcher(body):
    """List of (negated, kind, args) clauses, ANDed together."""
    clauses = []
    for line in body:
        if line in ("{", "}"):
            continue
        toks = line.split()
        negated = toks[0] == "not"
        if negated:
            toks = toks[1:]
        clauses.append((negated, toks[0], [_expand_placeholders(t) for t in toks[1:]]))
    return clauses


def _named_matches(clauses, path):
    for negated, kind, args in clauses:
        if kind == "path":
            hit = any(_caddy_path_match(a, path) for a in args)
        elif kind == "path_regexp":
            pattern = args[-1]  # optional leading name
            hit = re.search(pattern, path) is not None
        else:
            # header, method, host, ...: unknown for a bare URL, so assume it
            # can match (fail closed). A negated unknown clause can match too.
            hit = not negated
        if hit == negated:
            return False
    return True


def _ce_routes():
    """(directive, matcher, upstream, source line) for each handling rule in
    the CE snippet. `matcher` is ("path", p), ("named", clauses) or ("all",)."""
    entries = _snippet_lines(CADDY_CE.read_text(), "pi_dash_proxy")
    named, routes = {}, []
    for entry in entries:
        head = entry[0]
        toks = head.rstrip("{").split()
        if toks[0].startswith("@"):
            name = toks[0]
            body = entry[1:] if head.endswith("{") else [" ".join(toks[1:])]
            named[name] = _parse_named_matcher(body)
            continue
        directive = toks[0]
        assert directive in _MODELLED_DIRECTIVES, (
            f"CE Caddyfile uses `{directive}`, which this test does not model; "
            f"extend _ce_routes so logo routing is still checked: {head!r}"
        )
        if directive == "request_body":
            continue
        args = toks[1:]
        if args and (args[0].startswith("/") or args[0].startswith("@") or args[0] == "*"):
            m, rest = args[0], args[1:]
            if m.startswith("@"):
                matcher = ("named", m)
            elif m == "*":
                matcher = ("all",)
            else:
                matcher = ("path", _expand_placeholders(m))
        else:
            matcher, rest = ("all",), args
        routes.append((directive, matcher, " ".join(rest), head))
    resolved = []
    for directive, matcher, upstream, head in routes:
        if matcher[0] == "named":
            assert matcher[1] in named, f"undefined matcher in {head!r}"
            matcher = ("named", named[matcher[1]])
        resolved.append((directive, matcher, upstream, head))
    return resolved


def _route_matches(matcher, path):
    if matcher[0] == "all":
        return True
    if matcher[0] == "path":
        return _caddy_path_match(matcher[1], path)
    return _named_matches(matcher[1], path)


def _path_sort_key(route):
    # Single-path routes first, longest path first; for the same path with
    # and without a trailing `*`, the shorter (exact) one first.
    matcher = route[1]
    if matcher[0] != "path":
        return (1, 0, 0)
    return (0, -len(matcher[1].rstrip("*")), len(matcher[1]))


def _effective_ce_route(path):
    """The rule Caddy would hand `path` to, and every other matching rule
    whose order against it Caddy does not define."""
    matching = [r for r in _ce_routes() if _route_matches(r[1], path)]
    # `redir` sorts before `reverse_proxy`, so any matching redir wins.
    redirs = [r for r in matching if r[0] == "redir"]
    if redirs:
        return redirs[0], []
    proxies = [r for r in matching if r[0] == "reverse_proxy"]
    assert proxies, f"no CE rule handles {path}"
    path_routes = sorted((r for r in proxies if r[1][0] == "path"), key=_path_sort_key)
    named = [r for r in proxies if r[1][0] == "named"]
    catch_all = [r for r in proxies if r[1][0] == "all"]
    winner = (path_routes or named or catch_all)[0]
    # A named-matcher route has no defined order against path routes.
    ambiguous = [r for r in named if r is not winner] if path_routes else named[1:]
    return winner, ambiguous


def test_caddy_ce_routes_every_email_logo_to_web_new():
    # NEWPIDASH-382 (#3465) dropped the old `/static/* -> api:8000` rule:
    # the Rust API serves no static files. Every logo URL an email links to
    # must reach the web_new bundle through the dedicated logos rule.
    for name in sorted(EXPECTED_LOGOS):
        path = f"/static/logos/{name}"
        winner, ambiguous = _effective_ce_route(path)
        assert winner[0] == "reverse_proxy" and winner[1] == ("path", "/static/logos/*"), (
            f"{path} is handled by {winner[3]!r}, not the /static/logos/* route"
        )
        assert winner[2] == "web_new:3000", f"{path} goes to {winner[2]!r}, not web_new:3000"
        others = [r[3] for r in ambiguous if r[2] != "web_new:3000"]
        assert not others, f"named-matcher rules may capture {path} first: {others}"


def test_caddy_ce_routes_no_static_path_to_rust_api():
    # Whatever the spelling (spacing, a named matcher, a trailing slash),
    # no rule may send a /static/ URL to the Rust API.
    samples = ["/static", "/static/", "/static/app.css", "/static/logos/Logo.png"]
    offenders = sorted(
        {
            r[3]
            for r in _ce_routes()
            if r[0] == "reverse_proxy"
            and r[2].split()[0].startswith("api:")
            and any(_route_matches(r[1], s) for s in samples)
        }
    )
    assert not offenders, (
        f"CE must not route /static/ URLs to the Rust API, which serves no static files: {offenders}"
    )


def test_caddy_aio_serves_logos_from_web_new_bundle():
    text = CADDY_AIO.read_text()
    handle = "handle /static/logos/*"
    assert handle in text, "aio Caddyfile must serve /static/logos/* from the web bundle"
    assert "root * /app/web_new" in text[text.index(handle) : text.index(handle) + 400], (
        "aio logos handle must serve from /app/web_new"
    )
    assert text.index(handle) < text.index("BEGIN MIGRATED ROUTES"), (
        "aio logos handle must sit above the generated migrated-routes block"
    )


def test_web_new_nginx_serves_static_files_from_bundle_root():
    text = WEB_NEW_NGINX.read_text()
    assert "try_files $uri" in text, "web_new nginx must serve $uri (public/ files) from the bundle"
