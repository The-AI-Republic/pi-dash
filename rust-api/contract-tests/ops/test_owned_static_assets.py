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

import pytest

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


# --- Caddy CE routing guard ----------------------------------------------
#
# Caddy does not route in file order: it sorts directives by type, then by
# matcher specificity. Rather than emulate that order, the guard asks a
# question whose answer is the same under any order: could any rule other
# than one going to web_new handle a /static/logos/ URL? It
# over-approximates what each matcher can match (ignoring `not` and
# non-path clauses, treating a regexp or an unknown placeholder as "may
# match"), so it can report a harmless rule but cannot miss a capturing one.
# Directives and syntax it does not model fail the test instead of passing.

# Directives that handle no request themselves, so cannot capture one.
_PASSIVE_DIRECTIVES = {"request_body"}
_ROUTING_DIRECTIVES = {"reverse_proxy", "redir"}
# Values for env placeholders used by the shipped deployments (the
# documented default bucket is `uploads`).
_PLACEHOLDER_VALUES = {"BUCKET_NAME": "uploads"}
_LOGO_PREFIX = "/static/logos/"


def _caddy_tokens(line):
    """Split one Caddyfile line the way Caddy's lexer does: whitespace
    separates tokens, "..." and `...` quote (\\" escapes in "..."), and `#`
    starts a comment only at the start of a token."""
    tokens, cur, quote, in_token, i = [], [], None, False, 0
    while i < len(line):
        ch = line[i]
        if quote:
            if quote == '"' and ch == "\\" and i + 1 < len(line) and line[i + 1] == '"':
                cur.append('"')
                i += 1
            elif ch == quote:
                quote = None
            else:
                cur.append(ch)
        elif ch in " \t":
            if in_token:
                tokens.append("".join(cur))
                cur, in_token = [], False
        elif ch == "#" and not in_token:
            break
        elif ch in "\"`" and not in_token:
            quote, in_token = ch, True
        else:
            cur.append(ch)
            in_token = True
        i += 1
    assert not quote, f"unterminated quote in Caddyfile line: {line!r}"
    if in_token:
        tokens.append("".join(cur))
    return tokens


def _caddy_tree(text):
    """Top-level entries as (tokens, children); children is None for a
    one-line directive and a list of entries for a `{ ... }` block."""
    root = []
    stack = [root]
    for raw in text.splitlines():
        toks = _caddy_tokens(raw)
        if not toks:
            continue
        if toks == ["}"]:
            assert len(stack) > 1, "unbalanced `}` in Caddyfile"
            stack.pop()
            continue
        assert "{" not in toks[:-1] and "}" not in toks, f"unsupported brace layout: {raw!r}"
        if toks[-1] == "{":
            children = []
            stack[-1].append((toks[:-1], children))
            stack.append(children)
        else:
            stack[-1].append((toks, None))
    assert len(stack) == 1, "unclosed `{` in Caddyfile"
    return root


def _expand(token):
    def sub(m):
        name, _, default = m.group(1).partition(":")
        return _PLACEHOLDER_VALUES.get(name, default or "*")

    token = re.sub(r"\{\$([^}]+)\}", sub, token)
    return re.sub(r"\{[^}]*\}", "*", token)  # runtime placeholder: anything


def _ce_site_directives(text):
    """Directives of every site block, with `import pi_dash_proxy` inlined.
    Each site must import the snippet."""
    tree = _caddy_tree(text)
    snippets = {t[0][1:-1]: c for t, c in tree if c is not None and len(t) == 1 and t[0].startswith("(")}
    assert "pi_dash_proxy" in snippets, "CE Caddyfile has no (pi_dash_proxy) snippet"
    sites = [c for t, c in tree if c is not None and t and not t[0].startswith("(")]
    assert sites, "CE Caddyfile has no site block"
    out = []
    for site in sites:
        imports = [t for t, _ in site if t[0] == "import"]
        assert ["import", "pi_dash_proxy"] in imports, "a CE site block does not import pi_dash_proxy"
        for toks, children in site:
            if toks[0] == "import":
                assert toks == ["import", "pi_dash_proxy"], f"unmodelled import: {toks}"
                out.extend(snippets["pi_dash_proxy"])
            else:
                out.append((toks, children))
    return out


def _path_may_match(pattern, prefix):
    """Could Caddy's path matcher `pattern` match some path under `prefix`
    (or the bare prefix without its trailing slash)?"""
    p = _expand(pattern).lower()
    head = p.split("*", 1)[0]
    if "*" not in p:
        return p.startswith(prefix) or p == prefix.rstrip("/")
    return head.startswith(prefix) or prefix.startswith(head)


def _matcher_may_match(matcher, named, prefix):
    if matcher is None or matcher == "*":
        return True
    if not matcher.startswith("@"):
        return _path_may_match(matcher, prefix)
    assert matcher in named, f"undefined matcher {matcher}"
    # ANDed clauses: only positive path clauses can rule a prefix out.
    for kind, args in named[matcher]:
        if kind == "path" and not any(_path_may_match(a, prefix) for a in args):
            return False
    return True


def _upstream_host(addr):
    host = re.sub(r"^[a-z0-9+]+://", "", _expand(addr).lower())
    return re.split(r"[:/]", host, maxsplit=1)[0]


def _ce_rules(text):
    """(directive, matcher, upstream hosts, source) for each routing rule,
    plus the named matchers. Unmodelled directives fail here."""
    named, rules = {}, []
    for toks, children in _ce_site_directives(text):
        head = " ".join(toks)
        if toks[0].startswith("@"):
            body = [t for t, _ in children] if children is not None else [toks[1:]]
            named[toks[0]] = [(t[0], t[1:]) for t in body if t and t[0] != "not"]
            continue
        if toks[0] in _PASSIVE_DIRECTIVES:
            continue
        assert toks[0] in _ROUTING_DIRECTIVES, (
            f"CE Caddyfile uses `{toks[0]}`, which this guard does not model; "
            f"extend it so logo routing is still checked: {head!r}"
        )
        args = toks[1:]
        matcher = None
        if args and (args[0].startswith(("/", "@")) or args[0] == "*"):
            matcher, args = args[0], args[1:]
        hosts = []
        if toks[0] == "reverse_proxy":
            addrs = list(args) + [a for t, _ in children or [] if t[0] == "to" for a in t[1:]]
            assert addrs, f"reverse_proxy without an upstream: {head!r}"
            hosts = [_upstream_host(a) for a in addrs]
        rules.append((toks[0], matcher, hosts, head))
    return rules, named


def _logo_offenders(text):
    """Rules that could hand a /static/logos/ URL to something other than
    web_new, whatever order Caddy puts them in."""
    rules, named = _ce_rules(text)
    return [
        head
        for directive, matcher, hosts, head in rules
        if _matcher_may_match(matcher, named, _LOGO_PREFIX)
        and not (directive == "reverse_proxy" and hosts and set(hosts) == {"web_new"})
    ]


def _static_api_offenders(text):
    """Rules that could send a /static or /static/... URL to the Rust API.
    An upstream whose host cannot be read counts as the API."""
    rules, named = _ce_rules(text)
    return [
        head
        for directive, matcher, hosts, head in rules
        if directive == "reverse_proxy"
        and any(h in ("api", "*") or "*" in h for h in hosts)
        and _matcher_may_match(matcher, named, "/static/")
    ]


def test_caddy_ce_routes_every_email_logo_to_web_new():
    # NEWPIDASH-382 (#3465) dropped the old `/static/* -> api:8000` rule:
    # the Rust API serves no static files. Every logo URL an email links to
    # must reach the web_new bundle through the dedicated logos rule, and no
    # other rule may capture one first.
    text = CADDY_CE.read_text()
    rules, _ = _ce_rules(text)
    dedicated = [r for r in rules if r[0] == "reverse_proxy" and r[1] == "/static/logos/*" and r[2] == ["web_new"]]
    assert dedicated, "CE Caddyfile must route /static/logos/* to web_new"
    for name in sorted(EXPECTED_LOGOS):
        assert fnmatch.fnmatchcase(f"/static/logos/{name}", dedicated[0][1])
    offenders = _logo_offenders(text)
    assert not offenders, f"these CE rules may capture /static/logos/ URLs before web_new: {offenders}"


def test_caddy_ce_routes_no_static_path_to_rust_api():
    offenders = _static_api_offenders(CADDY_CE.read_text())
    assert not offenders, (
        f"CE must not route /static/ URLs to the Rust API, which serves no static files: {offenders}"
    )


# Each mutation of the shipped CE Caddyfile must trip the named guard. Most
# come from the PR #3673 dual reviews.
_SNIPPET_ANCHOR = "\treverse_proxy /live/* live:3000\n"
_SITE_ANCHOR = "\timport pi_dash_proxy\n"
_GUARD_MUTATIONS = [
    ("logo", _SNIPPET_ANCHOR, "reverse_proxy /static/logos/Logo.png api:8000"),
    ("logo", _SNIPPET_ANCHOR, "redir /static/logos/* /elsewhere"),
    ("logo", _SITE_ANCHOR, "redir /static/logos/* /elsewhere"),
    ("logo", _SNIPPET_ANCHOR, '@logos path_regexp "^/static/logos/"\n\tredir @logos /elsewhere'),
    ("logo", _SNIPPET_ANCHOR, "@s path /static/*\n\treverse_proxy @s api:8000"),
    ("logo", _SNIPPET_ANCHOR, "handle /static/* {\n\t\treverse_proxy web_new:3000\n\t}"),
    ("logo", _SNIPPET_ANCHOR, "reverse_proxy /static/* web_new:3000 api:8000"),
    ("logo", _SNIPPET_ANCHOR, "reverse_proxy /static/logos/* {$LOGO_UPSTREAM}"),
    ("api", _SNIPPET_ANCHOR, "reverse_proxy /static/css/* api:8000"),
    ("api", _SNIPPET_ANCHOR, "reverse_proxy\t /static/*\t\tapi:8000"),
    ("api", _SNIPPET_ANCHOR, "reverse_proxy /static/css/* http://api:8000"),
    ("api", _SNIPPET_ANCHOR, "reverse_proxy /static/css/* web_new:3000 api:8000"),
    ("api", _SITE_ANCHOR, "reverse_proxy /static/css/* {\n\t\tto http://api:8000\n\t}"),
    ("api", _SNIPPET_ANCHOR, "reverse_proxy /static api:8000"),
    ("api", _SNIPPET_ANCHOR, "reverse_proxy /static/css/* {$STATIC_UPSTREAM}"),
]


@pytest.mark.parametrize(("guard", "anchor", "rule"), _GUARD_MUTATIONS)
def test_caddy_ce_guards_catch_rerouted_static_urls(guard, anchor, rule):
    text = CADDY_CE.read_text()
    assert text.count(anchor) == 1, f"mutation anchor {anchor!r} not found once"
    mutated = text.replace(anchor, f"{anchor}\t{rule}\n")
    check = _logo_offenders if guard == "logo" else _static_api_offenders
    try:
        offenders = check(mutated)
    except AssertionError as err:
        # An unmodelled directive fails the guard outright: caught.
        assert "does not model" in str(err), f"guard broke on {rule!r}: {err}"
        return
    assert offenders, f"{guard} guard missed: {rule!r}"


@pytest.mark.parametrize(
    "rule",
    [
        "reverse_proxy /static/logos/* web_new:3000",
        "reverse_proxy /static/* web_new:3000",
        "reverse_proxy /static/logos/* http://web_new:3000",
        "reverse_proxy /assets/* api:8000",
        "# reverse_proxy /static/* api:8000",
    ],
)
def test_caddy_ce_guards_accept_harmless_rules(rule):
    mutated = CADDY_CE.read_text().replace(_SNIPPET_ANCHOR, f"{_SNIPPET_ANCHOR}\t{rule}\n")
    assert not _logo_offenders(mutated)
    assert not _static_api_offenders(mutated)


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
