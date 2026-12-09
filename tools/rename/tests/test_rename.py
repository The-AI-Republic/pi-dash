# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
"""Unit tests for tools/rename/rename.py (run: python3 -I -m unittest discover -s tools/rename/tests)."""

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
        self.assertIn("so.pidash.daemon", exact)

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


if __name__ == "__main__":
    unittest.main()
