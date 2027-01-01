#!/usr/bin/env python3
"""Unit tests for action_catalogue.py (stdlib unittest, no DB).

    python3 scripts/test_action_catalogue.py
"""

import contextlib
import io
import json
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import action_catalogue as ac  # noqa: E402


def write_tree(root, files):
    for rel, text in files.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(textwrap.dedent(text))


def run_cli(argv):
    out = io.StringIO()
    err = io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        rc = ac.main(argv)
    return rc, out.getvalue(), err.getvalue()


BASE_FILES = {
    "crates/api/src/lib.rs": """
        pub mod demo;
    """,
    "crates/api/src/demo/mod.rs": """
        use axum::routing::{get, post};

        pub mod handlers;
        pub mod paths;

        pub fn routes() -> Router<AppState> {
            Router::new()
                .route(
                    paths::LIST_PATH,
                    get(handlers::list)
                        .post(handlers::create)
                        .put(crate::edge::proxy)
                        .delete(crate::edge::proxy),
                )
                .route(
                    "/api/demo/{pk}/",
                    get(handlers::get_one).patch(crate::edge::proxy),
                )
                .route("/api/demo/helper/", owned_repo())
        }

        fn owned_repo() -> axum::routing::MethodRouter<AppState> {
            axum::routing::get(handlers::repo).delete(crate::edge::proxy)
        }

        #[cfg(test)]
        mod tests {
            fn router() {
                crate::demo::routes().route("/api/demo/test-only/", get(handlers::list));
            }
        }
    """,
    "crates/api/src/demo/paths.rs": """
        pub const LIST_PATH: &str = "/api/demo/";
    """,
    "crates/api/src/demo/handlers.rs": """
        pub async fn list() {}
        pub async fn create() {}
        pub async fn get_one() {}
        pub async fn repo() {
            let brace = '{';
            let _ = brace;
        }
    """,
}


class ParseAndEmit(unittest.TestCase):
    def test_parse_routes_resolves_paths_handlers_and_helpers(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_tree(root, BASE_FILES)
            parsed, dynamic, diagnostics = ac.parse_routes(root)
            self.assertEqual(diagnostics, [])
            self.assertEqual(dynamic, [])
            keys = sorted((e["frontend"], e["method"], e["path"]) for e in parsed)
            self.assertEqual(
                keys,
                [
                    ("web", "GET", "/api/demo/"),
                    ("web", "GET", "/api/demo/helper/"),
                    ("web", "GET", "/api/demo/{pk}/"),
                    ("web", "POST", "/api/demo/"),
                ],
            )
            by_key = {(e["method"], e["path"]): e for e in parsed}
            list_ep = by_key[("GET", "/api/demo/")]
            self.assertEqual(list_ep["handler"], "list")
            self.assertEqual(
                list_ep["handler_file"], "crates/api/src/demo/handlers.rs"
            )
            self.assertEqual(
                list_ep["handler_line_range"], [2, 2]
            )
            self.assertEqual(list_ep["contract_suite"], None)
            repo_ep = by_key[("GET", "/api/demo/helper/")]
            self.assertEqual(repo_ep["handler"], "repo")
            self.assertEqual(repo_ep["route_line"], 20)
            self.assertEqual(
                repo_ep["handler_file"], "crates/api/src/demo/handlers.rs"
            )
            self.assertEqual(repo_ep["handler_line_range"], [5, 8])

    def test_super_and_use_alias_resolution(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_tree(
                root,
                {
                    "crates/api/src/lib.rs": """
                        pub mod demo;
                    """,
                    "crates/api/src/demo/mod.rs": """
                        mod inner;
                        mod routes;
                        pub fn make() { routes::build() }
                    """,
                    "crates/api/src/demo/inner.rs": """
                        pub fn handler() {}
                    """,
                    "crates/api/src/demo/routes.rs": """
                        use super::inner as aliased;
                        pub fn build() {
                            axum::Router::new()
                                .route("/api/demo/one/", axum::routing::get(aliased::handler))
                                .route("/api/demo/two/", axum::routing::post(super::inner::handler));
                        }
                    """,
                },
            )
            parsed, dynamic, diagnostics = ac.parse_routes(root)
            self.assertEqual(diagnostics, [])
            self.assertEqual(len(parsed), 2)
            for ep in parsed:
                self.assertEqual(ep["handler"], "handler")
                self.assertEqual(ep["handler_file"], "crates/api/src/demo/inner.rs")

    def test_dynamic_route_is_reported_not_catalogued(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_tree(
                root,
                {
                    "crates/api/src/lib.rs": "pub mod shadow;",
                    "crates/api/src/shadow.rs": """
                        pub fn denylist_router(template: &str) -> axum::Router {
                            axum::Router::new().route(template, axum::routing::get(marker))
                        }
                        fn marker() {}
                    """,
                },
            )
            parsed, dynamic, diagnostics = ac.parse_routes(root)
            self.assertEqual(diagnostics, [])
            self.assertEqual(parsed, [])
            self.assertEqual(len(dynamic), 1)
            self.assertEqual(
                dynamic[0]["route_file"], "crates/api/src/shadow.rs"
            )

    def test_emit_writes_catalogue_and_check_passes_then_fails_on_new_route(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_tree(root, BASE_FILES)
            rc, out, err = run_cli(["--emit", "--root", str(root), "--no-seeds"])
            self.assertEqual(rc, 0, err)
            self.assertIn("action_catalogue actions=", out)
            self.assertTrue((root / ac.CATALOGUE_REL).is_file())
            self.assertTrue((root / ac.MARKDOWN_REL).is_file())

            rc, out, err = run_cli(["--check", "--root", str(root)])
            self.assertEqual(rc, 0, err)
            self.assertIn("action_catalogue: ok", out)

            # A new route without a record fails --check.
            mod = root / "crates/api/src/demo/mod.rs"
            mod.write_text(
                mod.read_text().replace(
                    '.route("/api/demo/helper/", owned_repo())',
                    '.route("/api/demo/helper/", owned_repo())\n'
                    '                .route("/api/demo/new/", get(handlers::list))',
                )
            )
            rc, out, err = run_cli(["--check", "--root", str(root)])
            self.assertEqual(rc, 1)
            self.assertIn("/api/demo/new/", err)
            self.assertIn("route has no record", err)

            # --emit refreshes the catalogue and --check passes again.
            rc, out, err = run_cli(["--emit", "--root", str(root), "--no-seeds"])
            self.assertEqual(rc, 0, err)
            rc, out, err = run_cli(["--check", "--root", str(root)])
            self.assertEqual(rc, 0, err)

    def test_check_fails_without_catalogue(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_tree(root, BASE_FILES)
            rc, out, err = run_cli(["--check", "--root", str(root)])
            self.assertEqual(rc, 1)
            self.assertIn("missing", err)

    def test_emit_preserves_edited_metadata_and_family_command(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_tree(root, BASE_FILES)
            rc, out, err = run_cli(["--emit", "--root", str(root), "--no-seeds"])
            self.assertEqual(rc, 0, err)
            cat_path = root / ac.CATALOGUE_REL
            data = json.loads(cat_path.read_text())
            first = data["actions"][0]
            first["family"] = "demo"
            first["state"] = "covered"
            first["in_scope"] = True
            first["frontends"] = ["web", "v1"]
            cat_path.write_text(json.dumps(data))

            rc, out, err = run_cli(["--emit", "--root", str(root), "--no-seeds"])
            self.assertEqual(rc, 0, err)
            data = json.loads(cat_path.read_text())
            kept = [a for a in data["actions"] if a["id"] == first["id"]][0]
            self.assertEqual(kept["family"], "demo")
            self.assertEqual(kept["state"], "covered")
            self.assertTrue(kept["in_scope"])
            self.assertEqual(kept["frontends"], ["web", "v1"])
            self.assertTrue(kept["endpoints"])
            self.assertTrue(kept["handler_files"])

            rc, out, err = run_cli(["--family", "demo", "--root", str(root)])
            self.assertEqual(rc, 0, err)
            self.assertIn(first["id"], out)
            self.assertIn("handler files:", out)

    def test_curated_module_and_read_actions(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_tree(root, BASE_FILES)
            reads = [
                (
                    "demo.list",
                    "demo",
                    "list",
                    "demo",
                    ["web", "v1"],
                    ["web GET /api/demo/"],
                )
            ]
            with mock.patch.object(ac, "CURATED_MODULES", {"demo"}), mock.patch.object(
                ac, "CURATED_READS", reads
            ):
                rc, out, err = run_cli(
                    ["--emit", "--reset", "--root", str(root)]
                )
            self.assertEqual(rc, 0, err)
            data = json.loads((root / ac.CATALOGUE_REL).read_text())
            by_id = {a["id"]: a for a in data["actions"]}
            self.assertIn("demo.list", by_id)
            rec = by_id["demo.list"]
            self.assertEqual(rec["kind"], "read")
            self.assertEqual(rec["origin"], "curated")
            self.assertEqual(rec["family"], "demo")
            self.assertTrue(rec["in_scope"])
            self.assertEqual(rec["frontends"], ["web", "v1"])
            self.assertEqual(rec["endpoints"][0]["method"], "GET")
            mod = by_id["demo.handlers.create"]
            self.assertEqual(mod["origin"], "module")
            self.assertEqual(mod["kind"], "write")
            self.assertFalse(mod["in_scope"])
            self.assertIsNone(mod["family"])
            self.assertFalse(any(a["origin"] == "auto" for a in data["actions"]))

    def test_seed_ids_and_frontend_pairing(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_tree(root, BASE_FILES)
            seed = (
                "demo.create",
                "demo",
                "create",
                "demo",
                ["web", "v1", "mcp"],
                ["web POST /api/demo/"],
            )
            with mock.patch.object(ac, "SEED_ACTIONS", [seed]):
                rc, out, err = run_cli(
                    ["--emit", "--reset", "--root", str(root)]
                )
            self.assertEqual(rc, 0, err)
            data = json.loads((root / ac.CATALOGUE_REL).read_text())
            rec = [a for a in data["actions"] if a["id"] == "demo.create"][0]
            self.assertEqual(rec["frontends"], ["web", "v1", "mcp"])
            self.assertTrue(rec["in_scope"])
            self.assertEqual(rec["kind"], "write")
            self.assertEqual(rec["state"], "inventoried")
            self.assertEqual(len(rec["endpoints"]), 1)
            self.assertEqual(rec["endpoints"][0]["method"], "POST")


class RealRepository(unittest.TestCase):
    def test_catalogue_check_passes_on_repository(self):
        root = Path(__file__).resolve().parent.parent
        if not (root / ac.CATALOGUE_REL).is_file():
            self.skipTest("catalogue has not been generated")
        rc, out, err = run_cli(["--check", "--root", str(root)])
        self.assertEqual(rc, 0, err)
        self.assertIn("action_catalogue: ok", out)
        self.assertIn("dynamic_routes=1", out)

    def test_seeded_write_actions_match_inventory_counts(self):
        root = Path(__file__).resolve().parent.parent
        cat_path = root / ac.CATALOGUE_REL
        if not cat_path.is_file():
            self.skipTest("catalogue has not been generated")
        data = json.loads(cat_path.read_text())
        seeded = [a for a in data["actions"] if a.get("origin") == "seed"]
        self.assertEqual(len(seeded), 77)
        pairing = {}
        for rec in seeded:
            pairing[tuple(rec["frontends"])] = pairing.get(tuple(rec["frontends"]), 0) + 1
        self.assertEqual(pairing.get(("web", "v1", "mcp")), 14)
        self.assertEqual(pairing.get(("v1", "mcp")), 2)
        self.assertEqual(pairing.get(("web", "v1")), 61)
        for rec in seeded:
            self.assertTrue(rec["in_scope"])
            self.assertEqual(rec["kind"], "write")
            # Seeded actions move through the catalogue lifecycle as they are
            # migrated, so any defined state is valid here.
            self.assertIn(rec["state"], ac.STATES)

    def test_scope_matches_frontend_count(self):
        root = Path(__file__).resolve().parent.parent
        cat_path = root / ac.CATALOGUE_REL
        if not cat_path.is_file():
            self.skipTest("catalogue has not been generated")
        data = json.loads(cat_path.read_text())
        for rec in data["actions"]:
            self.assertEqual(
                rec["in_scope"],
                len(set(rec["frontends"])) >= 2,
                rec["id"],
            )


if __name__ == "__main__":
    unittest.main()
