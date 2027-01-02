# Copyright (c) 2023-present AI Republic, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
"""Unit tests for tools/rename/rename.py (run: python3 -I -m unittest discover -s tools/rename/tests)."""

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import rename  # noqa: E402


CARGO_MAP = {
    "pidash-db": "opendash-db",
    "pidash-api": "opendash-api",
    "pi-dash-desktop": "open-dash-desktop",
}
NPM_MAP = {
    "@pidash/kit": "@open-dash/kit",
    "@pidash/api-client": "@open-dash/api-client",
    "@pidash/edition": "@open-dash/edition",
}


class CargoTest(unittest.TestCase):
    def rewrite(self, text):
        edit = rename.CodeEdit()
        return rename.rewrite_cargo(text, CARGO_MAP, "x/Cargo.toml", edit), edit

    def test_package_name(self):
        (out, changed), _ = self.rewrite('[package]\nname = "pidash-db"\n')
        self.assertTrue(changed)
        self.assertIn('name = "opendash-db"', out)

    def test_unmapped_package_untouched(self):
        (out, changed), _ = self.rewrite('[package]\nname = "pidash"\n')
        self.assertFalse(changed)
        self.assertIn('name = "pidash"', out)

    def test_bin_name_untouched(self):
        text = '[package]\nname = "pi-dash-desktop"\n\n[[bin]]\nname = "pi-dash-desktop"\n'
        (out, changed), _ = self.rewrite(text)
        self.assertTrue(changed)
        self.assertIn('[[bin]]\nname = "pi-dash-desktop"', out)
        self.assertIn('name = "open-dash-desktop"', out)

    def test_inline_dep_gets_package(self):
        (out, changed), _ = self.rewrite(
            '[dependencies]\npidash-db = { path = "../db" }\n')
        self.assertTrue(changed)
        self.assertIn('pidash-db = { path = "../db", package = "opendash-db" }', out)

    def test_workspace_inherited_dep_untouched(self):
        # [workspace.dependencies] carries `package =`; Cargo rejects it on
        # a `workspace = true` member entry.
        text = ('[dependencies]\npidash-db = { workspace = true }\n'
                'pidash-api = { workspace = true, features = ["x"] }\n')
        (out, changed), edit = self.rewrite(text)
        self.assertFalse(changed)
        self.assertEqual(out, text)
        self.assertFalse(edit.reports)

    def test_dep_key_kept(self):
        (out, _), _ = self.rewrite('[dependencies]\nxxx = { path = "../db" }\n'
                                   .replace("xxx", "pidash-db"))
        self.assertTrue(out.startswith("[dependencies]\npidash-db = "))

    def test_existing_package_mismatch_reported(self):
        (out, changed), edit = self.rewrite(
            '[dependencies]\npidash-db = { path = "../db", package = "other" }\n')
        self.assertFalse(changed)
        self.assertEqual(out, '[dependencies]\npidash-db = { path = "../db", package = "other" }\n')
        self.assertTrue(edit.reports)

    def test_matching_package_noop(self):
        (out, changed), edit = self.rewrite(
            '[dependencies]\npidash-db = { path = "../db", package = "opendash-db" }\n')
        self.assertFalse(changed)
        self.assertFalse(edit.reports)

    def test_version_only_reported(self):
        (_, changed), edit = self.rewrite('[dependencies]\npidash-db = "1.0"\n')
        self.assertFalse(changed)

    def test_table_style_dep(self):
        text = '[dependencies.pidash-db]\npath = "../db"\nversion = "0.1"\n'
        (out, changed), _ = self.rewrite(text)
        self.assertTrue(changed)
        self.assertIn('package = "opendash-db"', out)

    def test_idempotent(self):
        (out1, _), _ = self.rewrite('[package]\nname = "pidash-db"\n')
        (out2, changed2), _ = self.rewrite(out1)
        self.assertFalse(changed2)
        self.assertEqual(out1, out2)

    def test_profile_package_spec_renamed(self):
        text = ('[profile.dev.package.pidash-db]\n'
                'opt-level = 2\n'
                '[profile.dev.package.serde]\n'
                'opt-level = 3\n')
        (out, changed), _ = self.rewrite(text)
        self.assertTrue(changed)
        self.assertIn('[profile.dev.package.opendash-db]', out)
        self.assertIn('[profile.dev.package.serde]', out)
        (out2, changed2), _ = self.rewrite(out)
        self.assertFalse(changed2)
        self.assertEqual(out, out2)


class PackageJsonTest(unittest.TestCase):
    def rewrite(self, text, compat=False):
        edit = rename.CodeEdit()
        return rename.rewrite_package_json(text, NPM_MAP, "x/package.json",
                                           edit, compat), edit

    def test_name_and_deps(self):
        text = ('{\n  "name": "web",\n  "dependencies": {\n'
                '    "@pidash/kit": "workspace:*"\n  }\n}\n')
        (out, changed), _ = self.rewrite(text)
        self.assertTrue(changed)
        self.assertIn('"@open-dash/kit": "workspace:*"', out)
        self.assertNotIn("@pidash/kit", out)

    def test_compat_alias(self):
        text = ('{\n  "name": "web",\n  "dependencies": {\n'
                '    "@pidash/kit": "workspace:*"\n  }\n}\n')
        (out, changed), edit = self.rewrite(text, compat=True)
        self.assertTrue(changed)
        self.assertIn('"@open-dash/kit": "workspace:*",', out)
        self.assertIn('"@pidash/kit": "workspace:@open-dash/kit@*"', out)
        import json
        json.loads(out)  # still valid JSON

    def test_compat_alias_last_entry(self):
        text = ('{\n  "name": "web",\n  "dependencies": {\n'
                '    "other": "1.0",\n'
                '    "@pidash/kit": "workspace:*"\n  }\n}\n')
        (out, changed), _ = self.rewrite(text, compat=True)
        self.assertTrue(changed)
        import json
        data = json.loads(out)
        self.assertEqual(data["dependencies"]["@pidash/kit"],
                         "workspace:@open-dash/kit@*")

    def test_idempotent_with_alias(self):
        text = ('{\n  "name": "web",\n  "dependencies": {\n'
                '    "@pidash/kit": "workspace:*"\n  }\n}\n')
        (out1, _), _ = self.rewrite(text, compat=True)
        (out2, changed2), _ = self.rewrite(out1, compat=True)
        self.assertFalse(changed2)
        self.assertEqual(out1, out2)

    def test_alias_removed_when_compat_off(self):
        text = ('{\n  "name": "web",\n  "dependencies": {\n'
                '    "@pidash/kit": "workspace:*"\n  }\n}\n')
        (out1, _), _ = self.rewrite(text, compat=True)
        (out2, changed2), _ = self.rewrite(out1, compat=False)
        self.assertTrue(changed2)
        import json
        data = json.loads(out2)
        self.assertNotIn("@pidash/kit", data["dependencies"])
        self.assertEqual(data["dependencies"]["@open-dash/kit"], "workspace:*")
        (out3, changed3), _ = self.rewrite(out2, compat=False)
        self.assertFalse(changed3)

    def test_unparseable_reported(self):
        (_, changed), edit = self.rewrite("not json")
        self.assertFalse(changed)
        self.assertTrue(edit.reports)


class SlotTest(unittest.TestCase):
    def test_tsconfig_paths_confined(self):
        text = ('// "@pidash/kit" in a comment stays\n'
                '{\n  "compilerOptions": {\n    "paths": {\n'
                '      "@pidash/kit": ["../../kit/src"]\n    }\n  }\n}\n')
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_spec_tokens(text, NPM_MAP, "t.json",
                                                  edit, "paths")
        self.assertTrue(changed)
        self.assertIn('"@open-dash/kit": ["../../kit/src"]', out)
        self.assertIn('// "@pidash/kit" in a comment stays', out)

    def test_tsconfig_unscoped_root_name_not_substring(self):
        # The root package name (unscoped) must not match inside another
        # scope or a path: `@pi-dash/types` -> `src/vendor/pi-dash/types`.
        npm = dict(NPM_MAP, **{"pi-dash": "open-dash"})
        text = ('{\n  "compilerOptions": {\n    "paths": {\n'
                '      "@pi-dash/types": ["src/vendor/pi-dash/types"]\n'
                '    }\n  }\n}\n')
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_spec_tokens(text, npm, "t.json",
                                                  edit, "paths")
        self.assertFalse(changed)
        self.assertEqual(out, text)

    def test_imports(self):
        text = ('import { x } from "@pidash/kit";\n'
                'const y = require("@pidash/api-client");\n'
                '// "@pidash/kit" comment\n')
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_imports(text, NPM_MAP, "a.ts", edit)
        self.assertTrue(changed)
        self.assertIn('from "@open-dash/kit"', out)
        self.assertIn('require("@open-dash/api-client")', out)
        self.assertIn('// "@pidash/kit" comment', out)

    def test_bare_and_css_imports(self):
        text = ('import "@pidash/kit/kit.css";\n'
                '@import "@pidash/kit/tokens.css";\n'
                '@import "tailwindcss";\n')
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_imports(text, NPM_MAP, "a.css", edit)
        self.assertTrue(changed)
        self.assertIn('import "@open-dash/kit/kit.css";', out)
        self.assertIn('@import "@open-dash/kit/tokens.css";', out)
        self.assertIn('@import "tailwindcss";', out)
        self.assertNotIn("@pidash/", out)
        edit2 = rename.CodeEdit()
        out2, changed2 = rename.rewrite_imports(out, NPM_MAP, "a.css",
                                                edit2)
        self.assertFalse(changed2)
        self.assertEqual(out, out2)

    def test_css_slot(self):
        self.assertEqual(rename.code_slot_for("x/app.css"), "imports")

    def test_vi_mock_specifiers_rewritten(self):
        text = ('vi.mock("@pidash/api-client", async () => ({}));\n'
                'vi.doMock("@pidash/kit", () => ({}));\n'
                'vi.doUnmock("@pidash/kit");\n'
                'const m = vi.mocked(await import("@pidash/kit"));\n')
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_imports(text, NPM_MAP, "a.test.ts",
                                             edit)
        self.assertTrue(changed)
        self.assertIn('vi.mock("@open-dash/api-client"', out)
        self.assertIn('vi.doMock("@open-dash/kit"', out)
        self.assertIn('vi.doUnmock("@open-dash/kit")', out)
        self.assertIn('await import("@open-dash/kit")', out)
        self.assertNotIn("@pidash/", out)

    def test_flag_args(self):
        text = "run: cargo test -p pidash-db\nrun: pnpm --filter @pidash/kit lint\n"
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_flag_args(text, CARGO_MAP, NPM_MAP,
                                                "w.yml", edit)
        self.assertTrue(changed)
        self.assertIn("cargo test -p opendash-db", out)
        self.assertIn("pnpm --filter @open-dash/kit lint", out)

    def test_flag_prefix_not_clobbered(self):
        text = "run: cargo test -p pidash-db-extra\n"
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_flag_args(
            text, {**CARGO_MAP, "pidash-db-extra": "opendash-db-extra"},
            NPM_MAP, "w.yml", edit)
        self.assertTrue(changed)
        self.assertIn("-p opendash-db-extra", out)

    def test_adjacent_p_flags_both_rewritten(self):
        # A -p on an earlier line must not swallow the match: one run
        # rewrites both, so a re-run is a no-op (idempotency).
        text = ("cargo +1.93 clippy -p pidash-ipc --locked\n"
                "cargo +1.93 test -p pidash-ipc --locked\n")
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_flag_args(
            text, {**CARGO_MAP, "pidash-ipc": "opendash-ipc"},
            NPM_MAP, "w.yml", edit)
        self.assertTrue(changed)
        self.assertNotIn("pidash-ipc", out)
        self.assertEqual(out.count("-p opendash-ipc"), 2)
        edit2 = rename.CodeEdit()
        out2, changed2 = rename.rewrite_flag_args(
            out, {**CARGO_MAP, "pidash-ipc": "opendash-ipc"},
            NPM_MAP, "w.yml", edit2)
        self.assertFalse(changed2)
        self.assertEqual(out, out2)

    def test_flag_backslash_continuation(self):
        text = "run: cargo test \\\n  -p pidash-db\n"
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_flag_args(text, CARGO_MAP, NPM_MAP,
                                                "w.yml", edit)
        self.assertTrue(changed)
        self.assertIn("-p opendash-db", out)


class TextPhaseTest(unittest.TestCase):
    DOC = ("## X\n\n```frozen\nfrozen-string\n```\n\n"
           "```frozen-re\nfrozen-\\d+\n```\n")

    def test_frozen_line_skipped(self):
        import tempfile
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "a.md").write_text("has frozen-string and Pi Dash\n",
                                       encoding="utf-8")
            doc = root / "doc.md"
            doc.write_text(self.DOC, encoding="utf-8")
            entries = [{"files": ["*.md"], "old": "Pi Dash", "new": "Open Dash"}]
            frozen_exact, frozen_res = rename.parse_frozen_doc(self.DOC)
            edit = rename.run_text_phase(root, entries, frozen_exact,
                                         frozen_res, False)
            self.assertEqual((root / "a.md").read_text(encoding="utf-8"),
                             "has frozen-string and Pi Dash\n")
            self.assertTrue(edit.reports)

    def test_plain_line_rewritten(self):
        import tempfile
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "a.md").write_text("Pi Dash rules\n", encoding="utf-8")
            entries = [{"files": ["*.md"], "old": "Pi Dash", "new": "Open Dash"}]
            edit = rename.run_text_phase(root, entries, ["zzz"], [], False)
            self.assertEqual((root / "a.md").read_text(encoding="utf-8"),
                             "Open Dash rules\n")

    def test_copyright_header_untouched(self):
        import tempfile
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "a.py").write_text(
                "# Copyright (c) Pi Dash contributors\nx = 1\n",
                encoding="utf-8")
            entries = [{"files": ["*.py"], "old": "Pi Dash", "new": "Open Dash"}]
            rename.run_text_phase(root, entries, ["zzz"], [], False)
            self.assertIn("Copyright (c) Pi Dash contributors",
                          (root / "a.py").read_text(encoding="utf-8"))

    def test_new_contains_old_refused(self):
        import tempfile
        with tempfile.TemporaryDirectory() as tmp:
            lst = Path(tmp) / "list.toml"
            lst.write_text('[[rewrite]]\nfiles = ["*.md"]\nold = "Pi Dash"\n'
                           'new = "Pi Dash (Open Dash)"\n', encoding="utf-8")
            with self.assertRaises(SystemExit):
                rename.load_text_list(str(lst))

    def test_frozen_doc_parses_multiline(self):
        text = "## D3\n\n```frozen\n[[bin]]\nname = \"x\"\n```\n"
        exact, _ = rename.parse_frozen_doc(text)
        self.assertEqual(exact, ["[[bin]]\nname = \"x\""])


class FrozenParseTest(unittest.TestCase):
    def test_counts(self):
        doc = Path(__file__).resolve().parent.parent.parent.parent / "docs" / "rename" / "frozen-identifiers.md"
        if not doc.exists():
            self.skipTest("frozen doc not present")
        exact, patterns = rename.parse_frozen_doc(
            doc.read_text(encoding="utf-8"))
        self.assertGreater(len(exact), 100)
        self.assertIn("pidash_schema_migrations", exact)
        self.assertIn('pub(crate) const LEGACY_LABEL: &str = "so.pidash.daemon";', exact)

    def test_frozen_forms_survive_code_phase(self):
        # Guard code-phase e2e (NEWPIDASH-451): these entries must be precise
        # enough that `tools/rename --phase code` output keeps their counts.
        # Bare `pidash/`, `pidash-api`, `pidash-cloud`, `pidash-migrate` are
        # substrings of renamed package/import slots and must not be frozen.
        doc = Path(__file__).resolve().parent.parent.parent.parent / "docs" / "rename" / "frozen-identifiers.md"
        if not doc.exists():
            self.skipTest("frozen doc not present")
        exact, _ = rename.parse_frozen_doc(
            doc.read_text(encoding="utf-8"))
        self.assertIn('format!("pidash/{}", crate::RUNNER_VERSION)', exact)
        self.assertIn('format!("pidash-cli/{}", crate::RUNNER_VERSION)', exact)
        self.assertIn('[[bin]]\nname = "pidash-api"', exact)
        self.assertIn('"pidash-cloud"', exact)
        self.assertIn('[[bin]]\nname = "pidash-migrate"', exact)
        self.assertNotIn("pidash/", exact)
        self.assertNotIn("pidash-cli/", exact)
        self.assertNotIn("pidash-api", exact)
        self.assertNotIn("pidash-cloud", exact)
        self.assertNotIn("pidash-migrate", exact)


class ShippedMapTest(unittest.TestCase):
    def test_shipped_code_map_loads(self):
        shipped = Path(rename.__file__).resolve().parent / "code-map.toml"
        cargo, npm, compat = rename.load_code_map(str(shipped))
        self.assertIn("pidash-api", cargo)
        self.assertIn("@pidash/kit", npm)
        self.assertFalse(compat)


VITE_ALIAS = (
    "export default {\n"
    "  resolve: {\n"
    "    alias: [\n"
    "      { find: \"@pidash/api-client\", replacement: src(\"api\") },\n"
    "      { find: /^@pidash\\/kit$/, replacement: src(\"kit\") },\n"
    "      { find: \"@pidash/edition\", replacement: editionModule },\n"
    "      {\n"
    '        find: "@pidash/platform-target",\n'
    "        replacement: web,\n"
    "      },\n"
    "    ],\n"
    "  },\n"
    "};\n"
)
TSCONFIG_PATHS = (
    "{\n"
    '  "compilerOptions": {\n'
    '    "paths": {\n'
    '      "@pidash/edition": ["./oss.ts"],\n'
    '      "@pidash/kit": ["../../kit/src"]\n'
    "    }\n"
    "  }\n"
    "}\n"
)


class CompatTwinsTest(unittest.TestCase):
    def rewrite(self, text, region, compat):
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_spec_tokens(text, NPM_MAP, "w", edit,
                                                  region, compat)
        return out, changed, edit

    def test_vite_bare_key_rewritten(self):
        out, changed, _ = self.rewrite(VITE_ALIAS, "alias", False)
        self.assertTrue(changed)
        self.assertIn('{ find: "@open-dash/api-client"', out)
        self.assertIn("{ find: /^@open-dash\\/kit$/,", out)
        self.assertIn('{ find: "@open-dash/edition"', out)
        self.assertNotIn("@pidash/api-client", out)
        self.assertNotIn("@pidash\\/kit", out)
        # Unmapped virtual specifiers and multi-line entries are untouched.
        self.assertIn('find: "@pidash/platform-target",', out)

    def test_vite_compat_twins(self):
        out, changed, edit = self.rewrite(VITE_ALIAS, "alias", True)
        self.assertTrue(changed)
        self.assertFalse(edit.reports)
        self.assertIn('{ find: "@open-dash/api-client", replacement: src("api") },\n'
                      '      { find: "@pidash/api-client", replacement: src("api") },',
                      out)
        self.assertIn("{ find: /^@open-dash\\/kit$/, replacement: src(\"kit\") },\n"
                      "      { find: /^@pidash\\/kit$/, replacement: src(\"kit\") },",
                      out)
        self.assertIn('{ find: "@open-dash/edition", replacement: editionModule },\n'
                      '      { find: "@pidash/edition", replacement: editionModule },',
                      out)

    def test_vite_compat_rerun_noop(self):
        out1, _, _ = self.rewrite(VITE_ALIAS, "alias", True)
        edit = rename.CodeEdit()
        out2, changed2 = rename.rewrite_spec_tokens(out1, NPM_MAP, "w", edit,
                                                    "alias", True)
        self.assertFalse(changed2)
        self.assertEqual(out1, out2)
        self.assertFalse(edit.reports)

    def test_vite_p4b_removes_twins(self):
        out1, _, _ = self.rewrite(VITE_ALIAS, "alias", True)
        out2, changed2, edit = self.rewrite(out1, "alias", False)
        self.assertTrue(changed2)
        self.assertFalse(edit.reports)
        self.assertNotIn("@pidash/api-client", out2)
        self.assertNotIn("@pidash\\/kit", out2)
        self.assertNotIn("@pidash/edition", out2)
        self.assertIn('find: "@pidash/platform-target",', out2)
        self.assertIn('{ find: "@open-dash/edition"', out2)
        out3, changed3 = rename.rewrite_spec_tokens(out2, NPM_MAP, "w",
                                                    rename.CodeEdit(),
                                                    "alias", False)
        self.assertFalse(changed3)
        self.assertEqual(out2, out3)

    def test_tsconfig_compat_twins(self):
        out, changed, edit = self.rewrite(TSCONFIG_PATHS, "paths", True)
        self.assertTrue(changed)
        self.assertFalse(edit.reports)
        self.assertIn('"@open-dash/edition": ["./oss.ts"],\n'
                      '      "@pidash/edition": ["./oss.ts"],', out)
        self.assertIn('"@open-dash/kit": ["../../kit/src"],\n'
                      '      "@pidash/kit": ["../../kit/src"]', out)
        out2, changed2 = rename.rewrite_spec_tokens(out, NPM_MAP, "w",
                                                    rename.CodeEdit(),
                                                    "paths", True)
        self.assertFalse(changed2)
        self.assertEqual(out, out2)
        out3, changed3, edit3 = self.rewrite(out, "paths", False)
        self.assertTrue(changed3)
        self.assertFalse(edit3.reports)
        self.assertNotIn("@pidash/", out3)
        self.assertIn('"@open-dash/kit": ["../../kit/src"]', out3)
        # P4b lands exactly where a plain rename would: the last entry gets
        # its comma state back, so the result stays valid JSON.
        pure, _, _ = self.rewrite(TSCONFIG_PATHS, "paths", False)
        self.assertEqual(out3, pure)

    def test_hand_diverged_old_line_keeps_its_value(self):
        # The old line is not the new line's twin (different replacement),
        # so it is rewritten and twinned on its own; neither value is
        # clobbered and a re-run is stable.
        text = ("    alias: [\n"
                '      { find: "@open-dash/kit", replacement: a },\n'
                '      { find: "@pidash/kit", replacement: b },\n'
                "    ],\n")
        out, changed, edit = self.rewrite(text, "alias", True)
        self.assertTrue(changed)
        self.assertIn('{ find: "@open-dash/kit", replacement: a },', out)
        self.assertIn('{ find: "@open-dash/kit", replacement: b },', out)
        self.assertIn('{ find: "@pidash/kit", replacement: b },', out)
        out2, changed2 = rename.rewrite_spec_tokens(out, NPM_MAP, "w",
                                                    rename.CodeEdit(),
                                                    "alias", True)
        self.assertFalse(changed2)
        self.assertEqual(out, out2)

    def test_subpath_entry_twins(self):
        text = ("    alias: [\n"
                '      { find: "@pidash/kit/sub", replacement: s },\n'
                "    ],\n")
        out, _, _ = self.rewrite(text, "alias", True)
        self.assertIn('{ find: "@open-dash/kit/sub", replacement: s },\n'
                      '      { find: "@pidash/kit/sub", replacement: s },',
                      out)
        out2, changed2 = rename.rewrite_spec_tokens(out, NPM_MAP, "w",
                                                    rename.CodeEdit(),
                                                    "alias", True)
        self.assertFalse(changed2)
        self.assertEqual(out, out2)

    def test_vitest_slot(self):
        self.assertEqual(rename.code_slot_for("x/vitest.config.ts"), "vite")
        self.assertEqual(rename.code_slot_for("x/vite.config.ts"), "vite")

    def test_negated_filter_rewritten(self):
        text = "run: pnpm turbo run test --filter='!@pidash/kit' --filter='!@pidash/api-client'\n"
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_flag_args(text, CARGO_MAP, NPM_MAP,
                                                "w.yml", edit)
        self.assertTrue(changed)
        self.assertIn("--filter='!@open-dash/kit'", out)
        self.assertIn("--filter='!@open-dash/api-client'", out)
        edit2 = rename.CodeEdit()
        out2, changed2 = rename.rewrite_flag_args(out, CARGO_MAP, NPM_MAP,
                                                 "w.yml", edit2)
        self.assertFalse(changed2)
        self.assertEqual(out, out2)

    def test_quoted_positive_filter_rewritten(self):
        text = 'run: pnpm --filter "@pidash/kit" build\n'
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_flag_args(text, CARGO_MAP, NPM_MAP,
                                                "w.yml", edit)
        self.assertTrue(changed)
        self.assertIn('pnpm --filter "@open-dash/kit" build', out)

    def test_unmapped_filter_untouched(self):
        text = "run: pnpm turbo run test --filter='!web_new'\n"
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_flag_args(text, CARGO_MAP, NPM_MAP,
                                                "w.yml", edit)
        self.assertFalse(changed)
        self.assertEqual(out, text)


class LibPinTest(unittest.TestCase):
    def rewrite(self, text, has_lib):
        edit = rename.CodeEdit()
        return (rename.rewrite_cargo(text, CARGO_MAP, "x/Cargo.toml", edit,
                                    has_lib=has_lib), edit)

    def test_lib_name_pinned_on_rename(self):
        text = '[package]\nname = "pidash-db"\nversion = "0.1.0"\n'
        (out, changed), _ = self.rewrite(text, True)
        self.assertTrue(changed)
        self.assertIn('name = "opendash-db"', out)
        self.assertIn('[lib]\nname = "pidash_db"', out)

    def test_lib_pin_is_idempotent(self):
        text = '[package]\nname = "pidash-db"\nversion = "0.1.0"\n'
        (out1, _), _ = self.rewrite(text, True)
        (out2, changed2), _ = self.rewrite(out1, True)
        self.assertFalse(changed2)
        self.assertEqual(out1, out2)

    def test_lib_block_placed_before_next_section(self):
        text = ('[package]\nname = "pidash-db"\nversion = "0.1.0"\n\n'
                '[dependencies]\nfoo = "1"\n')
        (out, _), _ = self.rewrite(text, True)
        self.assertIn('[lib]\nname = "pidash_db"\n\n[dependencies]', out)

    def test_no_lib_without_library_target(self):
        text = ('[package]\nname = "pi-dash-desktop"\n\n'
                '[[bin]]\nname = "pi-dash-desktop"\n')
        (out, changed), _ = self.rewrite(text, False)
        self.assertTrue(changed)
        self.assertNotIn('[lib]', out)

    def test_existing_lib_section_not_duplicated(self):
        text = ('[package]\nname = "pidash-db"\n\n[lib]\nname = "custom"\n')
        (out, _), _ = self.rewrite(text, True)
        self.assertEqual(out.count('[lib]'), 1)
        self.assertIn('name = "custom"', out)


class ContribTest(unittest.TestCase):
    def test_commands_and_example_prose_rewritten(self):
        text = ('cargo clippy -p pidash-api --all-targets\n'
                'cargo test -p pidash-api\n'
                'Replace `pidash-api` with the crate you changed.\n')
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_contrib(text, CARGO_MAP,
                                              "CONTRIBUTING.md", edit)
        self.assertTrue(changed)
        self.assertIn('cargo clippy -p opendash-api --all-targets', out)
        self.assertIn('cargo test -p opendash-api', out)
        self.assertIn('Replace `opendash-api` with the crate you changed.',
                      out)

    def test_contrib_is_idempotent(self):
        text = ('cargo test -p pidash-api\n'
                'Replace `pidash-api` with the crate you changed.\n')
        edit = rename.CodeEdit()
        out1, _ = rename.rewrite_contrib(text, CARGO_MAP,
                                         "CONTRIBUTING.md", edit)
        edit2 = rename.CodeEdit()
        out2, changed2 = rename.rewrite_contrib(out1, CARGO_MAP,
                                               "CONTRIBUTING.md", edit2)
        self.assertFalse(changed2)
        self.assertEqual(out1, out2)

    def test_contrib_slot_routing(self):
        self.assertEqual(rename.code_slot_for("CONTRIBUTING.md"), "contrib")
        self.assertEqual(rename.code_slot_for("docs/CONTRIBUTING.md"),
                         None)


class DeskFiltersTest(unittest.TestCase):
    def test_fake_filter_strings_rewritten(self):
        text = ('if [[ "$*" == *"--filter @pidash/kit build"* ]]; then\n'
                'if [[ "${1:-}" == "--filter" && "${2:-}" == "@pidash/kit" ]]; then\n'
                'kit = next(i for i, l in enumerate(calls) if "--filter @pidash/kit build" in l)\n')
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_desk_filters(
            text, NPM_MAP, "desktop/tests/test_x.py", edit)
        self.assertTrue(changed)
        self.assertNotIn("@pidash/kit", out)
        self.assertEqual(out.count("@open-dash/kit"), 3)

    def test_desk_frozen_fixtures_untouched(self):
        # Split so the frozen release-tag literal never appears in source:
        # rename-guard counts frozen strings tree-wide, tests included.
        text = ('TAG = "pidash' + '-v0.1.2"\n'
                'ARCHIVE = f"pidash-{TARGET}.tar.xz"\n'
                'self.assertIn("pidash-ipc", path_dependencies("runner"))\n')
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_desk_filters(
            text, NPM_MAP, "desktop/tests/test_x.py", edit)
        self.assertFalse(changed)
        self.assertEqual(out, text)

    def test_desk_repo_slug_untouched(self):
        # The bare `pi-dash` root name is a frozen repo slug here, not the
        # npm package: the repo itself is not renamed.
        # Split so the frozen repo-slug literal never appears in source.
        text = ('REPO = "The-AI-Republic/' + 'pi-dash"\n'
                'URL = "https://github.com/The-AI-Republic/' + 'pi-dash/releases"\n')
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_desk_filters(
            text, {**NPM_MAP, "pi-dash": "open-dash"},
            "desktop/tests/test_x.py", edit)
        self.assertFalse(changed)
        self.assertEqual(out, text)

    def test_desk_is_idempotent(self):
        text = 'if [[ "$*" == *"--filter @pidash/kit build"* ]]; then\n'
        edit = rename.CodeEdit()
        out1, _ = rename.rewrite_desk_filters(
            text, NPM_MAP, "desktop/tests/test_x.py", edit)
        edit2 = rename.CodeEdit()
        out2, changed2 = rename.rewrite_desk_filters(
            out1, NPM_MAP, "desktop/tests/test_x.py", edit2)
        self.assertFalse(changed2)
        self.assertEqual(out1, out2)

    def test_desk_slot_routing(self):
        self.assertEqual(
            rename.code_slot_for("desktop/tests/test_dev_prep.py"),
            "deskfilters")
        self.assertEqual(rename.code_slot_for("desktop/scripts/dev-prep.sh"),
                         "flags")


class CheckTablesTest(unittest.TestCase):
    MAP = ('    ["@pidash/kit", "packages/kit/src/index.ts"],\n'
           '    ["@pidash/edition", editionModule],\n'
           '    ["@pidash/platform-target", `${WEB_NEW}src/core/platform/web.ts`],\n')

    def test_alias_map_gains_twins(self):
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_check_tables(
            self.MAP, NPM_MAP, "apps/web_new/checks/test-impact.mjs", edit)
        self.assertTrue(changed)
        self.assertIn('["@open-dash/kit", "packages/kit/src/index.ts"],', out)
        self.assertIn('["@open-dash/edition", editionModule],', out)
        self.assertNotIn("@open-dash/platform-target", out)
        self.assertIn('["@pidash/kit", "packages/kit/src/index.ts"],', out)

    def test_twins_are_idempotent(self):
        edit = rename.CodeEdit()
        out1, _ = rename.rewrite_check_tables(
            self.MAP, NPM_MAP, "apps/web_new/checks/test-impact.mjs", edit)
        edit2 = rename.CodeEdit()
        out2, changed2 = rename.rewrite_check_tables(
            out1, NPM_MAP, "apps/web_new/checks/test-impact.mjs", edit2)
        self.assertFalse(changed2)
        self.assertEqual(out1, out2)

    def test_parse_expectation_follows_rename(self):
        text = ('      { from: "@pidash/kit", names: new Set(["DataTable"]) },\n'
                '    expect(resolveSpecifier("x", "@pidash/kit", fileSet))\n')
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_check_tables(
            text, NPM_MAP, "apps/web_new/checks/test-impact.test.mjs", edit)
        self.assertTrue(changed)
        self.assertIn('{ from: "@open-dash/kit", names', out)
        self.assertIn('resolveSpecifier("x", "@pidash/kit", fileSet)', out)

    def test_checktables_slot_routing(self):
        self.assertEqual(
            rename.code_slot_for("apps/web_new/checks/test-impact.mjs"),
            "checktables")
        self.assertEqual(
            rename.code_slot_for("apps/web_new/checks/test-impact.test.mjs"),
            "checktables")
        self.assertEqual(
            rename.code_slot_for("apps/web_new/checks/test-changed.mjs"),
            "imports")


class DetectorTwinsTest(unittest.TestCase):
    TOKENS = ("const EDITION_TOKENS = [\n"
              "  /@pidash\\/edition/,\n"
              "  /core\\/edition/,\n"
              "  /\\bedition\\.flags\\b/,\n"
              "];\n")
    TWIN = ("const EDITION_TOKENS = [\n"
            "  /@(?:pidash|open-dash)\\/edition/,\n"
            "  /core\\/edition/,\n"
            "  /\\bedition\\.flags\\b/,\n"
            "];\n")

    def rewrite(self, text, compat):
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_detectors(
            text, NPM_MAP, "x/sweep.test.ts", edit, compat)
        return out, changed, edit

    def test_compat_twins_escaped_scope(self):
        out, changed, edit = self.rewrite(self.TOKENS, True)
        self.assertTrue(changed)
        self.assertFalse(edit.reports)
        self.assertEqual(out, self.TWIN)

    def test_unmapped_scope_untouched(self):
        text = "[/@pidash\\/platform-target/, \"platform target\"],\n"
        out, changed, _ = self.rewrite(text, True)
        self.assertFalse(changed)
        self.assertEqual(out, text)

    def test_compat_rerun_noop(self):
        out1, _, _ = self.rewrite(self.TOKENS, True)
        out2, changed2, edit2 = self.rewrite(out1, True)
        self.assertFalse(changed2)
        self.assertEqual(out1, out2)
        self.assertFalse(edit2.reports)

    def test_p4b_collapses_twins(self):
        out1, _, _ = self.rewrite(self.TOKENS, True)
        out2, changed2, edit2 = self.rewrite(out1, False)
        self.assertTrue(changed2)
        self.assertFalse(edit2.reports)
        self.assertIn("/@open-dash\\/edition/", out2)
        self.assertNotIn("@pidash", out2)
        out3, changed3 = rename.rewrite_detectors(
            out2, NPM_MAP, "x/sweep.test.ts", rename.CodeEdit(), False)
        self.assertFalse(changed3)
        self.assertEqual(out2, out3)

    def test_p4b_rewrites_stray_old(self):
        out, changed, _ = self.rewrite(self.TOKENS, False)
        self.assertTrue(changed)
        self.assertIn("/@open-dash\\/edition/", out)

    def test_quoted_specifiers_untouched(self):
        text = 'import { x } from "@pidash/kit";\n'
        out, changed, _ = self.rewrite(text, True)
        self.assertFalse(changed)
        self.assertEqual(out, text)


class AllowlistTest(unittest.TestCase):
    BASE = ('{\n'
            '  "web_new": [\n'
            '    "@expo-google-fonts/inter",\n'
            '    "@pidash/api-client",\n'
            '    "@pidash/kit",\n'
            '    "react"\n'
            '  ],\n'
            '  "@pidash/kit": ["lucide-react"]\n'
            '}\n')

    def rewrite(self, text, compat):
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_allowlist(
            text, NPM_MAP, "apps/web_new/allowlist.json", edit, compat)
        return out, changed, edit

    def test_compat_adds_twins_as_sorted_block(self):
        out, changed, edit = self.rewrite(self.BASE, True)
        self.assertTrue(changed)
        self.assertFalse(edit.reports)
        self.assertIn('"@open-dash/api-client",\n'
                      '    "@open-dash/kit",\n'
                      '    "@pidash/api-client",\n'
                      '    "@pidash/kit",', out)
        # The per-package transitive-dependency key keeps its shape.
        self.assertIn('"@pidash/kit": ["lucide-react"]', out)
        json.loads(out)

    def test_compat_rerun_noop(self):
        out1, _, _ = self.rewrite(self.BASE, True)
        out2, changed2, edit2 = self.rewrite(out1, True)
        self.assertFalse(changed2)
        self.assertEqual(out1, out2)
        self.assertFalse(edit2.reports)

    def test_last_entry_twin_takes_comma(self):
        text = ('{\n'
                '  "web_new": [\n'
                '    "react",\n'
                '    "@pidash/kit"\n'
                '  ]\n'
                '}\n')
        out, changed, _ = self.rewrite(text, True)
        self.assertTrue(changed)
        self.assertIn('"@open-dash/kit",\n    "@pidash/kit"\n', out)
        json.loads(out)

    def test_p4b_removes_twins(self):
        out1, _, _ = self.rewrite(self.BASE, True)
        out2, changed2, edit2 = self.rewrite(out1, False)
        self.assertTrue(changed2)
        self.assertFalse(edit2.reports)
        self.assertNotIn('"@pidash/kit",', out2)
        self.assertNotIn('"@pidash/api-client",', out2)
        # The per-package transitive-dependency key keeps its shape.
        self.assertIn('"@pidash/kit": ["lucide-react"]', out2)
        self.assertIn('"@open-dash/kit",', out2)
        json.loads(out2)
        out3, changed3 = rename.rewrite_allowlist(
            out2, NPM_MAP, "apps/web_new/allowlist.json",
            rename.CodeEdit(), False)
        self.assertFalse(changed3)
        self.assertEqual(out2, out3)

    def test_unparsable_reported(self):
        out, changed, edit = self.rewrite("{nope", True)
        self.assertFalse(changed)
        self.assertEqual(out, "{nope")
        self.assertTrue(edit.reports)

    def test_allowlist_slot_routing(self):
        self.assertEqual(
            rename.code_slot_for("apps/web_new/allowlist.json"),
            "allowlist")


CRATE_IMPORTS = {
    "pidash_db": "opendash_db",
    "pidash_services": "opendash_services",
    "pidash_sdk": "opendash_sdk",
    "pidash_cloud_db": "opendash_cloud_db",
}


class CrateImportsTest(unittest.TestCase):
    def test_shipped_crate_imports_load(self):
        shipped = Path(rename.__file__).resolve().parent / "code-map.toml"
        imports = rename.load_crate_imports(str(shipped))
        self.assertEqual(imports["pidash_db"], "opendash_db")
        self.assertEqual(imports["pidash_ipc"], "opendash_ipc")
        self.assertEqual(imports["pidash_cloud_api"], "opendash_cloud_api")
        self.assertNotIn("pidash_migration", imports)
        self.assertNotIn("pidash_cloud_migration", imports)
        self.assertNotIn("pidash", imports)

    def test_cargo_strips_lib_pin_and_renames_dep_keys(self):
        text = (
            '[package]\nname = "opendash-services"\n\n'
            '[lib]\nname = "pidash_services"\n\n'
            '[dependencies]\n'
            'pidash-db = { path = "../db", package = "opendash-db" }\n'
            'pidash-sdk = { workspace = true }\n'
            'pidash-migration = { path = "../migration" }\n'
        )
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_cargo(
            text, CARGO_MAP, "rust-api/crates/services/Cargo.toml", edit,
            has_lib=True, crate_imports=CRATE_IMPORTS)
        self.assertTrue(changed)
        self.assertNotIn('[lib]', out)
        self.assertNotIn('name = "pidash_services"', out)
        self.assertIn('opendash-db = { path = "../db" }\n', out)
        self.assertIn('opendash-sdk = { workspace = true }\n', out)
        self.assertIn('pidash-migration = { path = "../migration" }\n', out)
        # Idempotent.
        out2, changed2 = rename.rewrite_cargo(
            out, CARGO_MAP, "rust-api/crates/services/Cargo.toml",
            rename.CodeEdit(), has_lib=True, crate_imports=CRATE_IMPORTS)
        self.assertFalse(changed2)
        self.assertEqual(out, out2)

    def test_cargo_keeps_workspace_alias_for_migration_crate(self):
        text = (
            '[workspace.dependencies]\n'
            'pidash-sdk = { git = "https://example.invalid/r", rev = "abc", package = "opendash-sdk" }\n'
            'pidash-cloud-db = { path = "crates/cloud-db", package = "opendash-cloud-db" }\n'
        )
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_cargo(
            text, CARGO_MAP, "rust-cloud/Cargo.toml", edit,
            crate_imports=CRATE_IMPORTS, keep_workspace_aliases={"pidash-sdk"})
        self.assertTrue(changed)
        self.assertIn(
            'opendash-sdk = { git = "https://example.invalid/r", rev = "abc" }\n',
            out)
        self.assertIn(
            'pidash-sdk = { git = "https://example.invalid/r", rev = "abc", package = "opendash-sdk" }\n',
            out)
        self.assertIn('opendash-cloud-db = { path = "crates/cloud-db" }\n', out)
        # Idempotent.
        out2, changed2 = rename.rewrite_cargo(
            out, CARGO_MAP, "rust-cloud/Cargo.toml", rename.CodeEdit(),
            crate_imports=CRATE_IMPORTS, keep_workspace_aliases={"pidash-sdk"})
        self.assertFalse(changed2)
        self.assertEqual(out, out2)

    def test_rust_rewrites_code_and_comments_but_never_strings(self):
        src = (
            "//! See [`pidash_db::Pool`] and `pidash_services::run`.\n"
            "use pidash_db::entity::issues;\n"
            "extern crate pidash_services;\n"
            "const WIRE: &str = \"pidash_db::literal\";\n"
            "const RAW: &str = r#\"pidash_services::raw\"#;\n"
            "const BYTES: &[u8] = b\"pidash_db\";\n"
            "fn f<'a>(r#type: &'a str) -> &'a str {\n"
            "    /* nested /* pidash_db */ comment */\n"
            "    let _ = pidash_services::ok(r#type);\n"
            "    WIRE\n"
            "}\n"
        )
        edit = rename.CodeEdit()
        out, changed = rename.rewrite_rust_crates(
            src, CRATE_IMPORTS, "rust-api/crates/api/src/lib.rs", edit)
        self.assertTrue(changed)
        self.assertIn("[`opendash_db::Pool`]", out)
        self.assertIn("`opendash_services::run`", out)
        self.assertIn("use opendash_db::entity::issues;", out)
        self.assertIn("extern crate opendash_services;", out)
        self.assertIn("/* nested /* opendash_db */ comment */", out)
        self.assertIn("opendash_services::ok(r#type)", out)
        # Strings stay untouched.
        self.assertIn('const WIRE: &str = "pidash_db::literal";', out)
        self.assertIn('const RAW: &str = r#"pidash_services::raw"#;', out)
        self.assertIn('const BYTES: &[u8] = b"pidash_db";', out)
        # Idempotent.
        out2, changed2 = rename.rewrite_rust_crates(
            out, CRATE_IMPORTS, "rust-api/crates/api/src/lib.rs",
            rename.CodeEdit())
        self.assertFalse(changed2)
        self.assertEqual(out, out2)

    def test_rust_lexes_escaped_single_quote_char_literal(self):
        src = (
            "const CHARS: [char; 2] = ['\\'','a'];\n"
            'const WIRE: &str = "pidash_db::literal";\n'
            "use pidash_db::ok;\n"
        )
        out, changed = rename.rewrite_rust_crates(
            src, CRATE_IMPORTS, "rust-api/crates/api/src/lib.rs",
            rename.CodeEdit())
        self.assertTrue(changed)
        self.assertIn("const CHARS: [char; 2] = ['\\'','a'];", out)
        self.assertIn('const WIRE: &str = "pidash_db::literal";', out)
        self.assertIn("use opendash_db::ok;", out)

    def test_surface_rs_rewrites_snapshot_string_prefix(self):
        src = (
            'const P: &str = concat!("pidash_sdk::", "a");\n'
            'use pidash_sdk::a::B;\n'
        )
        out, changed = rename.rewrite_rust_crates(
            src, CRATE_IMPORTS, "rust-api/crates/sdk/tests/surface.rs",
            rename.CodeEdit())
        self.assertTrue(changed)
        self.assertIn('concat!("opendash_sdk::", "a")', out)
        self.assertIn('use opendash_sdk::a::B;', out)

    def test_crate_path_refs_anchors_on_double_colon(self):
        text = (
            "upstream pidash_api {\n"
            "  proxy_pass http://pidash_api;\n"
            "}\n"
            "Calls `pidash_services::domain::run`.\n"
            'RE = re.compile(r"\\bpidash_services::domain\\b")\n'
        )
        out, changed = rename.rewrite_crate_path_refs(
            text, CRATE_IMPORTS, "rust-api/README.md", rename.CodeEdit())
        self.assertTrue(changed)
        self.assertIn("upstream pidash_api", out)
        self.assertIn("http://pidash_api;", out)
        self.assertIn("`opendash_services::domain::run`", out)
        self.assertIn(r'r"\bopendash_services::domain\b"', out)


if __name__ == "__main__":
    unittest.main()
