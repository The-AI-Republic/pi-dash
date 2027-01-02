# tools/rename

Bulk rename tooling for the Pi Dash -> Open Dash rename
(design `.ai_design/rename_open_dash/design.md`, §5 P1, §6.1, §6.3).

## Files

- `rename.py` — the tool. Python 3.9+ stdlib only; always run with
  `python3 -I` (isolated: no env vars, no cwd dependence, no user site).
  Idempotent: re-running over its own output changes nothing.
- `code-map.toml` — the §4 name map (data, reviewed with the design).
- `guard.py` — the `rename-guard` CI check (4 checks, see below).
- `tests/` — run from the repo root:
  `python3 -I -m unittest discover -s tools/rename/tests -t .`
- `text-rewrites.toml` — does NOT live here. Each text phase (P3, P5) gets
  its own reviewed list, kept with the PR or phase docs and passed as
  `--list`. Nothing is renamed from prose without a reviewed list.

## rename.py

```sh
# What WOULD change (per-folder table + every distinct rewrite):
python3 -I tools/rename/rename.py --phase code --dry-run
python3 -I tools/rename/rename.py --phase text --list <phase>/text-rewrites.toml --dry-run

# Actually change:
python3 -I tools/rename/rename.py --phase code
python3 -I tools/rename/rename.py --phase text --list <phase>/text-rewrites.toml
```

`--phase code` rewrites only the §6.1 slots: `Cargo.toml` `[package] name`,
dependency `package =` keys, and `[profile.*.package.<name>]` override
headers (dependency keys stay, so
`use pidash_db::…` lines are untouched; `[[bin]]` names are never touched),
`package.json` names/deps, `tsconfig*.json` `paths`, `vite.config.*` and
`vitest.config.*` aliases (quoted or bare `alias:` keys; `find: "…"` and
`find: /…/` regex forms), `import … from "@pidash/…"` specifiers (incl.
bare side-effect imports, dynamic `import()`, `require()`, `vi.mock` /
`vi.doMock` / `vi.doUnmock` specifiers, and CSS `@import`), and `cargo -p` /
`--filter` arguments in CI, Dockerfiles and scripts (including negated and
quoted filter forms such as `--filter='!@pidash/kit'`, which name the same
package and must follow the rename or the exclusion silently stops
matching). Anything else it finds is reported, not changed. Lock files are
never edited (regenerated per design §6.4).

Two more slots keep the gates green without touching code. Renaming
`[package] name` pins `[lib] name` to the old crate name when the manifest
has a library target (no explicit `[lib]` yet, `src/lib.rs` present) and
`[crate_imports]` is empty:
dependency keys stay old by design, so with the pin every
`use pidash_*::…` path — other crates', the crate's own bins, tests and
doctests — keeps resolving, and no `.rs` file has to change. Bin-only
manifests (no `src/lib.rs`) never get a `[lib]` section.

When `[crate_imports]` is populated in `code-map.toml` (OPENDASH-520),
`--phase code` finishes the Rust crate-import rename: it drops those
`[lib] name = "pidash_*"` pins, renames dependency keys from `pidash-*`
to `opendash-*` (stripping redundant `package =` attributes, while
keeping any `[workspace.dependencies]` alias still inherited by an
untouched migration crate), rewrites crate identifiers in `.rs` code and
doc comments (never string literals, except the `SURFACE.txt` snapshot
strings in `rust-api/crates/sdk/tests/surface.rs`), and updates
`pidash_*::` path references in `SURFACE.txt`, guard scripts, docs and
contract tests. Migration directories (`rust-api/crates/migration/`,
`rust-cloud/crates/cloud-migration/`) are never touched. For `.rs` files,
`guard.py` check 3 accepts `cargo fmt` reformatting (whitespace, trailing
commas, and `use` import sorting) while still rejecting any token,
string or comment drift.
`CONTRIBUTING.md` example commands (`cargo -p`) and the "Replace … with
the crate you changed" prose follow the rename (the docs check requires
every command there to name real crates). The `desktop/tests/*.py` shell
fakes assert exact `pnpm --filter` argv, so `@`-scoped npm tokens follow
the rename there (bare `pi-dash` repo slugs and `pidash-*` fixtures are
frozen and never match). The `test-impact` check tables follow too:
`apps/web_new/checks/test-impact.mjs` keeps its old alias keys and gains
`@open-dash/*` twins (both names resolve during the window, except
`@pidash/platform-target`, which has no new alias and stays single), and
parse expectations (`from: "@…"`) in its test assert what the renamed
sources contain. Resolver behavior cases (`resolveSpecifier("x",
"@pidash/…")`) prove the old names still resolve and are left alone; the
P4b pass drops them with the aliases.

`--phase code --compat-aliases` (or `enabled = true` under
`[compat_aliases]` in `code-map.toml`) keeps the old npm names as aliases
pointing at the new ones — the P4a -> P4b window. That covers
`package.json` (old names as `workspace:` aliases) and the resolver twins:
`tsconfig` `paths` entries and Vite `alias` entries (string and regex
`find:` forms) keep an old-name twin beside the rewritten entry, so both
names resolve to the same target during the window. Steady state is off;
the P4a PR turns it on and the P4b PR turns it back off (twins and alias
lines are removed again). The guard re-runs the tool with the repo's own
`code-map.toml`, so both sides of the window check out exactly.

`--phase text` applies a reviewed list:

```toml
[[rewrite]]
files = ["apps/web_new/src/**", "docs/**"]
old = "Pi Dash"
new = "Open Dash"
```

A line is never touched when it contains a frozen string (parsed from
`docs/rename/frozen-identifiers.md`: every `frozen` block is one exact
string, every `frozen-re` block one regex per line), matches a frozen
pattern, is a copyright header (`Copyright (c)`), or lies in an excluded
path (design §3: contract-tests, the frozen frontend and packages,
`release/`, history). Skipped matches are reported with file and line. A
list entry whose `new` contains `old` is refused outright (it could not be
idempotent).

## guard.py (rename-guard)

Runs on PRs labelled `rename` (`.github/workflows/rename-guard.yml`) and
fails when, between base and head:

1. a migration file is added or edited;
2. the occurrence count of a string frozen in BOTH the base and head docs
   changes. Entries added or removed in the PR are reported as notices for
   reviewer attention (this is how a deliberate re-freeze, e.g. P5 stored
   text, lands: doc change and code change in one reviewed PR);
3. the PR body contains `rename-phase: code` and the PR's diff differs from
   `tools/rename --phase code` output (plus lock files). Extra tool flags
   come from a `rename-flags:` body line (only `--compat-aliases`).
   Preparatory edits that are not tool output (e.g. switching a Dockerfile
   to path filters) must land in a separate PR _without_ the `rename`
   label;
4. a file under `.github/workflows/` other than `rename-guard.yml` itself
   is added, deleted or renamed, or its job-ID set changes (G2: workflow
   names and check names are frozen; contents may still change).

`tools/rename/`, `docs/rename/` and `.github/` are excluded from check 3
(they are covered by checks 2 and 4). The P1 PR that introduces all of this
must NOT carry the `rename` label: there is no baseline to count against
yet. The guard workflow runs the tool's own unit tests first, so a broken
tool fails loudly.
