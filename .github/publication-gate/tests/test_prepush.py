# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""Tests for the maintainer pre-push scanner.

A push is refused when anything it would make public holds a credential or
a denylisted marker, wherever it sits in what is pushed: a commit between
the old and new tip, a renamed path, a commit message, an annotated tag's
text or name, an archive or an image layer. What the remote already has is
not scanned again.

Run with: python -m unittest discover -s .github/publication-gate/tests
"""

import contextlib
import gzip
import io
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
import unittest.mock
import zipfile

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

import prepush  # noqa: E402

PREPUSH = HERE.parent / "prepush.py"

# Built at runtime so this file holds neither a credential shape nor the
# marker as one string.
MARKER = "".join(["zq-synthetic", "-codename"])
TOKEN = "".join(["gh", "p_", "Zz9" * 12])
ZERO = "0" * 40

GIT_ENV = {
    "GIT_CONFIG_GLOBAL": os.devnull,
    "GIT_CONFIG_NOSYSTEM": "1",
    "GIT_AUTHOR_NAME": "Test",
    "GIT_AUTHOR_EMAIL": "test@example.invalid",
    "GIT_COMMITTER_NAME": "Test",
    "GIT_COMMITTER_EMAIL": "test@example.invalid",
    "GIT_TERMINAL_PROMPT": "0",
}


def _tar(members, gz=False):
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz" if gz else "w") as tar:
        for name, data in members.items():
            info = tarfile.TarInfo(name)
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
    return buf.getvalue()


class Repo:
    """A work repository with a bare `origin`, both in a temp directory."""

    def __init__(self, root):
        self.root = pathlib.Path(root)
        self.remote = self.root / "remote.git"
        self.work = self.root / "work"
        self.env = {**os.environ, **GIT_ENV}
        self.git("init", "-q", "--bare", "-b", "main", str(self.remote), cwd=self.root)
        self.git("init", "-q", "-b", "main", str(self.work), cwd=self.root)
        self.git("config", "commit.gpgsign", "false")
        self.git("config", "tag.gpgsign", "false")
        self.git("remote", "add", "origin", str(self.remote))

    def git(self, *args, cwd=None, check=True, input=None):
        done = subprocess.run(
            ["git", *args],
            cwd=cwd or self.work,
            env=self.env,
            input=input,
            capture_output=True,
            check=False,
        )
        if check and done.returncode != 0:
            raise AssertionError(f"git {' '.join(args)} failed: {done.stderr.decode(errors='replace')}")
        return done

    def out(self, *args):
        return self.git(*args).stdout.decode().strip()

    def write(self, path, data):
        p = self.work / path
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_bytes(data if isinstance(data, bytes) else data.encode())

    def commit(self, message="change", **files):
        # Keyword names stand for paths: `__` is a slash and the last `_`
        # starts the extension (src__tool_py is src/tool.py).
        for name, data in files.items():
            path = name.replace("__", "/")
            head, sep, ext = path.rpartition("_")
            if sep and "/" not in ext:
                path = f"{head}.{ext}"
            self.write(path, data)
        self.git("add", "-A")
        self.git("commit", "-q", "--allow-empty", "-m", message)
        return self.out("rev-parse", "HEAD")

    def publish(self, ref="main"):
        """Push without the hook, as if this history were already public."""
        self.git("push", "-q", "--no-verify", "origin", f"HEAD:refs/heads/{ref}")
        self.git("fetch", "-q", "origin")

    def update(self, local, remote_ref):
        sha = self.out("rev-parse", local)
        remote_sha = self.git("rev-parse", "--verify", "-q", f"refs/remotes/origin/{remote_ref.split('/')[-1]}", check=False)
        old = remote_sha.stdout.decode().strip() if remote_ref.startswith("refs/heads/") and remote_sha.returncode == 0 else ZERO
        return prepush.Update(local, sha, remote_ref, old)

    def scan(self, *updates, denylist=(MARKER,)):
        return prepush.scan_push(str(self.work), "origin", list(updates), list(denylist), [], url=str(self.remote))

    def add_gate(self):
        """Commit a copy of the gate, as a checkout of this repository has it."""
        dest = self.work / ".github" / "publication-gate"
        dest.mkdir(parents=True)
        for name in ("gate.py", "prepush.py", "allowlist.txt", "ruleset.json"):
            shutil.copy2(HERE.parent / name, dest / name)
        return self.commit("add the publication gate")


class PrePushTestCase(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.repo = Repo(self._tmp.name)
        self.repo.commit("base", README="hello\n")
        self.repo.publish()

    def tearDown(self):
        self._tmp.cleanup()

    def assertBlocked(self, findings, rule=None):
        self.assertTrue(findings, "expected the push to be refused")
        if rule:
            self.assertIn(rule, {f.rule for f in findings}, [str(f) for f in findings])
        for f in findings:
            self.assertNotIn(MARKER.lower(), str(f).lower(), "a report must never print the marker")
            self.assertNotIn(TOKEN, str(f), "a report must never print the credential")


class IntermediateCommits(PrePushTestCase):
    def test_clean_push_passes(self):
        self.repo.commit("docs", docs__guide_md="nothing secret here\n")
        self.assertEqual(self.repo.scan(self.repo.update("HEAD", "refs/heads/main")), [])

    def test_credential_added_then_removed_is_blocked(self):
        self.repo.commit("add config", config_env=f"TOKEN={TOKEN}\n")
        self.repo.commit("remove config", config_env="TOKEN=\n")
        self.assertBlocked(self.repo.scan(self.repo.update("HEAD", "refs/heads/main")), "github-token")

    def test_marker_added_then_removed_is_blocked(self):
        self.repo.commit("add", notes_txt=f"see {MARKER} for details\n")
        self.repo.commit("drop")
        (self.repo.work / "notes.txt").unlink()
        self.repo.commit("drop for real")
        self.assertBlocked(self.repo.scan(self.repo.update("HEAD", "refs/heads/main")), "denylist")

    def test_marker_in_utf16_file_is_blocked(self):
        self.repo.commit("wide", res__strings_txt=f"name={MARKER}\n".encode("utf-16-le"))
        self.repo.commit("clean", res__strings_txt="name=x\n")
        self.assertBlocked(self.repo.scan(self.repo.update("HEAD", "refs/heads/main")), "denylist")

    def test_leak_in_a_commit_message_is_blocked(self):
        self.repo.commit(f"port the {MARKER} importer")
        self.assertBlocked(self.repo.scan(self.repo.update("HEAD", "refs/heads/main")), "denylist")

    def test_credential_in_a_commit_message_is_blocked(self):
        self.repo.commit(f"debug with {TOKEN}")
        self.assertBlocked(self.repo.scan(self.repo.update("HEAD", "refs/heads/main")), "github-token")

    def test_leak_in_an_author_identity_is_blocked(self):
        self.repo.write("a.txt", "a\n")
        self.repo.git("add", "-A")
        self.repo.git("commit", "-q", "-m", "x", f"--author=Dev <dev@{MARKER}.example>")
        self.assertBlocked(self.repo.scan(self.repo.update("HEAD", "refs/heads/main")), "denylist")

    def test_leak_only_in_an_evil_merge_is_blocked(self):
        self.repo.git("checkout", "-q", "-b", "side")
        self.repo.commit("side", side_txt="side\n")
        self.repo.git("checkout", "-q", "main")
        self.repo.commit("main", main_txt="main\n")
        self.repo.git("merge", "-q", "--no-commit", "side")
        self.repo.write("merged.txt", f"TOKEN={TOKEN}\n")
        self.repo.git("add", "-A")
        self.repo.git("commit", "-q", "-m", "merge side")
        self.repo.commit("tidy")
        (self.repo.work / "merged.txt").unlink()
        self.repo.commit("tidy more")
        self.assertBlocked(self.repo.scan(self.repo.update("HEAD", "refs/heads/main")), "github-token")

    def test_what_the_remote_already_has_is_not_scanned_again(self):
        # Already public, so refusing the next push would not unpublish it.
        self.repo.commit("old", old_txt=f"see {MARKER}\n")
        self.repo.publish()
        self.repo.commit("new", new_txt="clean\n")
        self.assertEqual(self.repo.scan(self.repo.update("HEAD", "refs/heads/main")), [])

    def test_a_new_branch_is_scanned_from_where_it_leaves_the_remote(self):
        self.repo.git("checkout", "-q", "-b", "feature")
        self.repo.commit("one", a_txt=f"{TOKEN}\n")
        self.repo.commit("two", a_txt="clean\n")
        self.assertBlocked(self.repo.scan(self.repo.update("HEAD", "refs/heads/feature")), "github-token")

    def test_a_push_to_a_url_trusts_what_that_url_advertises(self):
        self.repo.commit("old", old_txt=f"see {MARKER}\n")
        self.repo.publish()
        self.repo.commit("new", new_txt="clean\n")
        update = self.repo.update("HEAD", "refs/heads/main")._replace(remote_sha=ZERO)
        url = str(self.repo.remote)
        self.assertEqual(prepush.scan_push(str(self.repo.work), url, [update], [MARKER], [], url=url), [])

    def test_an_unreachable_remote_scans_everything(self):
        # Without the remote's own list of refs nothing is known public.
        self.repo.commit("old", old_txt=f"see {MARKER}\n")
        self.repo.publish()
        update = self.repo.update("HEAD", "refs/heads/main")._replace(remote_sha=ZERO)
        missing = str(pathlib.Path(self._tmp.name) / "gone.git")
        findings = prepush.scan_push(str(self.repo.work), "origin", [update], [MARKER], [], url=missing)
        self.assertBlocked(findings, "denylist")

    def test_a_stale_tracking_ref_does_not_hide_a_leak(self):
        # The leak reached origin/feature, then another clone force-pushed
        # feature without it. This clone never fetched, so its tracking ref
        # still names the leaky commit, which the remote no longer has.
        base = self.repo.out("rev-parse", "HEAD")
        self.repo.git("checkout", "-q", "-b", "feature")
        self.repo.commit("leak", a_txt=f"see {MARKER}\n")
        self.repo.publish("feature")
        self.repo.git("update-ref", "refs/heads/feature", base, cwd=self.repo.remote)
        self.repo.commit("more", b_txt="clean\n")
        update = prepush.Update("refs/heads/feature", self.repo.out("rev-parse", "HEAD"), "refs/heads/feature", base)
        self.assertBlocked(self.repo.scan(update), "denylist")

    def test_a_deletion_pushes_nothing(self):
        self.assertEqual(self.repo.scan(prepush.Update("(delete)", ZERO, "refs/heads/old", self.repo.out("rev-parse", "HEAD"))), [])


class Renames(PrePushTestCase):
    def test_rename_to_a_marker_path_and_back_is_blocked(self):
        self.repo.commit("add", src__tool_py="print('hi')\n")
        self.repo.publish()
        self.repo.git("mv", "src/tool.py", f"src/{MARKER}_tool.py")
        self.repo.commit("rename")
        self.repo.git("mv", f"src/{MARKER}_tool.py", "src/tool.py")
        self.repo.commit("rename back")
        # The file's content is already on the remote; only its new name is not.
        self.assertBlocked(self.repo.scan(self.repo.update("HEAD", "refs/heads/main")), "denylist")

    def test_directory_renamed_to_a_marker_is_blocked(self):
        self.repo.commit("add", pkg__a_py="a = 1\n")
        self.repo.publish()
        self.repo.git("mv", "pkg", MARKER)
        self.repo.commit("move")
        self.assertBlocked(self.repo.scan(self.repo.update("HEAD", "refs/heads/main")), "denylist")

    def test_rename_with_a_leak_edited_in_is_blocked(self):
        self.repo.commit("add", cfg__app_ini="[app]\nname=x\n")
        self.repo.publish()
        self.repo.git("mv", "cfg/app.ini", "cfg/app2.ini")
        self.repo.write("cfg/app2.ini", f"[app]\nname=x\ntoken={TOKEN}\n")
        self.repo.commit("rename and edit")
        self.repo.write("cfg/app2.ini", "[app]\nname=x\n")
        self.repo.commit("clean")
        self.assertBlocked(self.repo.scan(self.repo.update("HEAD", "refs/heads/main")), "github-token")

    def test_plain_rename_passes(self):
        self.repo.commit("add", src__tool_py="print('hi')\n")
        self.repo.publish()
        self.repo.git("mv", "src/tool.py", "src/cli.py")
        self.repo.commit("rename")
        self.assertEqual(self.repo.scan(self.repo.update("HEAD", "refs/heads/main")), [])


class Tags(PrePushTestCase):
    def tag(self, name, message):
        self.repo.git("tag", "-a", name, "-m", message)
        return self.repo.update(f"refs/tags/{name}", f"refs/tags/{name}")

    def test_marker_in_annotated_tag_text_is_blocked(self):
        self.assertBlocked(self.repo.scan(self.tag("v1.0.0", f"Release built from {MARKER}")), "denylist")

    def test_credential_in_annotated_tag_text_is_blocked(self):
        self.assertBlocked(self.repo.scan(self.tag("v1.0.1", f"notes\n\ntoken {TOKEN}\n")), "github-token")

    def test_marker_in_a_tag_name_is_blocked(self):
        self.assertBlocked(self.repo.scan(self.tag(f"{MARKER}-v1", "release")), "denylist")

    def test_marker_in_a_lightweight_tag_name_is_blocked(self):
        self.repo.git("tag", f"{MARKER}-light")
        update = self.repo.update(f"refs/tags/{MARKER}-light", f"refs/tags/{MARKER}-light")
        self.assertBlocked(self.repo.scan(update), "denylist")

    def test_marker_in_a_branch_name_is_blocked(self):
        self.assertBlocked(self.repo.scan(self.repo.update("HEAD", f"refs/heads/{MARKER}/fix")), "denylist")

    def test_tag_of_a_tag_is_opened(self):
        self.repo.git("tag", "-a", "inner", "-m", f"inner {MARKER}")
        self.repo.git("tag", "-a", "outer", "-m", "outer", "inner")
        self.assertBlocked(self.repo.scan(self.repo.update("refs/tags/outer", "refs/tags/outer")), "denylist")

    def test_clean_annotated_tag_passes(self):
        self.assertEqual(self.repo.scan(self.tag("v2.0.0", "Release 2.0.0")), [])


class ArchivesAndImages(PrePushTestCase):
    def test_zip_with_a_credential_in_an_intermediate_commit_is_blocked(self):
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as zf:
            zf.writestr("deploy/.env", f"TOKEN={TOKEN}\n")
        self.repo.commit("add bundle", bundle_zip=buf.getvalue())
        (self.repo.work / "bundle.zip").unlink()
        self.repo.commit("remove bundle")
        self.assertBlocked(self.repo.scan(self.repo.update("HEAD", "refs/heads/main")), "github-token")

    def test_tarball_with_a_marker_is_blocked(self):
        self.repo.commit("add", dist__src_tar_gz=_tar({"src/readme.txt": f"{MARKER}\n".encode()}, gz=True))
        self.assertBlocked(self.repo.scan(self.repo.update("HEAD", "refs/heads/main")), "denylist")

    def test_marker_in_an_archive_member_name_is_blocked(self):
        self.repo.commit("add", dist__src_tar=_tar({f"src/{MARKER}.txt": b"ok\n"}))
        self.assertBlocked(self.repo.scan(self.repo.update("HEAD", "refs/heads/main")), "denylist")

    def test_docker_image_layer_leak_is_blocked(self):
        layer = _tar({"etc/app/secret.env": f"TOKEN={TOKEN}\n".encode()})
        image = _tar({
            "manifest.json": json.dumps([{"Config": "cfg.json", "Layers": ["abc/layer.tar"]}]).encode(),
            "cfg.json": b"{}",
            "abc/layer.tar": layer,
        })
        self.repo.commit("add image", images__app_tar=image)
        (self.repo.work / "images" / "app.tar").unlink()
        self.repo.commit("drop image")
        self.assertBlocked(self.repo.scan(self.repo.update("HEAD", "refs/heads/main")), "github-token")

    def test_oci_image_compressed_layer_leak_is_blocked(self):
        layer = gzip.compress(_tar({"opt/app/notes.txt": f"{MARKER}\n".encode()}))
        image = _tar({
            "oci-layout": b'{"imageLayoutVersion":"1.0.0"}',
            "index.json": b"{}",
            "blobs/sha256/" + "a" * 64: layer,
        })
        self.repo.commit("add oci", images__app_oci_tar=image)
        self.assertBlocked(self.repo.scan(self.repo.update("HEAD", "refs/heads/main")), "denylist")

    def test_blob_the_scanner_cannot_open_is_blocked(self):
        self.repo.commit("add", data__blob_zst=b"\x28\xb5\x2f\xfd" + b"\0" * 64)
        self.assertBlocked(self.repo.scan(self.repo.update("HEAD", "refs/heads/main")), "unreadable")


class Reporting(PrePushTestCase):
    def test_a_finding_names_the_object_to_look_for(self):
        sha = self.repo.commit("add", a_txt=f"{TOKEN}\n")
        self.repo.commit("clean", a_txt="x\n")
        blob = self.repo.out("rev-parse", f"{sha}:a.txt")
        findings = self.repo.scan(self.repo.update("HEAD", "refs/heads/main"))
        self.assertTrue(any(blob[:12] in str(f) for f in findings), [str(f) for f in findings])

    def test_a_denylist_finding_hides_the_path_but_names_the_object(self):
        sha = self.repo.commit("add", **{f"{MARKER}_txt": "x\n"})
        findings = self.repo.scan(self.repo.update("HEAD", "refs/heads/main"))
        self.assertBlocked(findings, "denylist")
        tree = self.repo.out("rev-parse", f"{sha}^{{tree}}")
        self.assertTrue(any(tree[:12] in str(f) for f in findings), [str(f) for f in findings])


class Hook(PrePushTestCase):
    """The scanner as git runs it: a pre-push hook reading ref updates on stdin."""

    def run_main(self, argv, stdin="", env=None):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = prepush.main(argv, stdin=io.StringIO(stdin), env=env or {})
        return code, out.getvalue() + err.getvalue()

    def denylist_file(self, *markers):
        path = pathlib.Path(self._tmp.name) / "denylist.txt"
        path.write_text("# private markers\n" + "".join(f"{m}\n" for m in markers))
        return str(path)

    def stdin_for(self, *updates):
        return "".join(f"{u.local_ref} {u.local_sha} {u.remote_ref} {u.remote_sha}\n" for u in updates)

    def test_parse_updates(self):
        text = f"refs/heads/main {'a' * 40} refs/heads/main {'b' * 40}\n\n(delete) {ZERO} refs/heads/x {'c' * 40}\n"
        self.assertEqual(
            prepush.parse_updates(text),
            [
                prepush.Update("refs/heads/main", "a" * 40, "refs/heads/main", "b" * 40),
                prepush.Update("(delete)", ZERO, "refs/heads/x", "c" * 40),
            ],
        )

    def test_malformed_input_is_refused(self):
        with self.assertRaises(ValueError):
            prepush.parse_updates("refs/heads/main abc\n")

    def test_main_refuses_a_leaky_push(self):
        self.repo.commit("add", a_txt=f"{MARKER}\n")
        self.repo.commit("clean", a_txt="x\n")
        stdin = self.stdin_for(self.repo.update("HEAD", "refs/heads/main"))
        code, output = self.run_main(
            ["--repo", str(self.repo.work), "--denylist-file", self.denylist_file(MARKER), "origin", str(self.repo.remote)], stdin
        )
        self.assertEqual(code, 1, output)
        self.assertIn("push refused", output)
        self.assertNotIn(MARKER, output)

    def test_main_passes_a_clean_push(self):
        self.repo.commit("add", a_txt="x\n")
        stdin = self.stdin_for(self.repo.update("HEAD", "refs/heads/main"))
        code, output = self.run_main(
            ["--repo", str(self.repo.work), "--denylist-file", self.denylist_file(MARKER), "origin", str(self.repo.remote)], stdin
        )
        self.assertEqual(code, 0, output)

    def test_main_refuses_to_run_without_a_denylist(self):
        self.repo.commit("add", a_txt="x\n")
        stdin = self.stdin_for(self.repo.update("HEAD", "refs/heads/main"))
        code, output = self.run_main(["--repo", str(self.repo.work), "origin"], stdin)
        self.assertEqual(code, 1, output)
        self.assertIn("denylist", output)

    def test_main_reads_the_denylist_from_the_environment(self):
        import base64

        self.repo.commit("add", a_txt=f"{MARKER}\n")
        stdin = self.stdin_for(self.repo.update("HEAD", "refs/heads/main"))
        env = {"PUBLICATION_DENYLIST": base64.b64encode(f"{MARKER}\n".encode()).decode()}
        code, output = self.run_main(["--repo", str(self.repo.work), "origin"], stdin, env=env)
        self.assertEqual(code, 1, output)

    def test_main_reads_the_denylist_file_from_git_config(self):
        self.repo.commit("add", a_txt=f"{MARKER}\n")
        self.repo.git("config", "publication-gate.denylistFile", self.denylist_file(MARKER))
        stdin = self.stdin_for(self.repo.update("HEAD", "refs/heads/main"))
        code, output = self.run_main(["--repo", str(self.repo.work), "origin"], stdin)
        self.assertEqual(code, 1, output)

    def test_ref_option_checks_without_pushing(self):
        self.repo.git("checkout", "-q", "-b", "feature")
        self.repo.commit("add", a_txt=f"{TOKEN}\n")
        code, output = self.run_main(
            ["--repo", str(self.repo.work), "--denylist-file", self.denylist_file(MARKER), "--ref", "HEAD:refs/heads/feature", "origin"]
        )
        self.assertEqual(code, 1, output)
        self.assertIn("github-token", output)

    @unittest.skipUnless(shutil.which("sh"), "needs a POSIX shell")
    def test_git_push_runs_the_hook_and_the_remote_gets_nothing(self):
        hooks = pathlib.Path(self._tmp.name) / "hooks"
        hooks.mkdir()
        hook = hooks / "pre-push"
        hook.write_text(f'#!/bin/sh\nexec "{sys.executable}" -I "{PREPUSH}" "$@"\n')
        hook.chmod(0o755)
        self.repo.git("config", "core.hooksPath", str(hooks))
        self.repo.git("config", "publication-gate.denylistFile", self.denylist_file(MARKER))

        self.repo.commit("leak", a_txt=f"{MARKER}\n")
        self.repo.commit("hide it", a_txt="x\n")
        pushed = self.repo.git("push", "origin", "HEAD:refs/heads/main", check=False)
        self.assertNotEqual(pushed.returncode, 0, pushed.stderr)
        self.assertNotIn(MARKER, pushed.stderr.decode())
        remote_main = self.repo.git("rev-parse", "main", cwd=self.repo.remote).stdout.decode().strip()
        self.assertNotEqual(remote_main, self.repo.out("rev-parse", "HEAD"))

        # Rewrite the history without the leak, and the push goes through.
        self.repo.git("reset", "-q", "--hard", "origin/main")
        self.repo.commit("clean", a_txt="x\n")
        pushed = self.repo.git("push", "origin", "HEAD:refs/heads/main", check=False)
        self.assertEqual(pushed.returncode, 0, pushed.stderr)

    def test_ref_option_refuses_an_option_like_name(self):
        code, output = self.run_main(
            ["--repo", str(self.repo.work), "--denylist-file", self.denylist_file(MARKER), "--ref", "--all:refs/heads/x", "origin"]
        )
        self.assertEqual(code, 1, output)
        self.assertIn("push refused", output)

    def test_an_unexpected_scanner_error_is_a_clean_refusal(self):
        import tarfile as tf

        self.repo.commit("add", a_txt="x\n")
        stdin = self.stdin_for(self.repo.update("HEAD", "refs/heads/main"))

        def broken(*args, **kwargs):
            raise tf.ReadError("truncated member")

        with unittest.mock.patch.object(prepush.gate, "_scan_stream", broken):
            code, output = self.run_main(
                ["--repo", str(self.repo.work), "--denylist-file", self.denylist_file(MARKER), "origin", str(self.repo.remote)], stdin
            )
        self.assertEqual(code, 1, output)
        self.assertIn("push refused", output)
        self.assertNotIn("Traceback", output)

    def test_self_test_covers_commits_tree_names_and_tags(self):
        self.assertTrue(prepush.self_test([MARKER]))
        with unittest.mock.patch.object(prepush, "_tree_entries", lambda raw: []):
            self.assertFalse(prepush.self_test([MARKER]), "tree names not scanned")
        with unittest.mock.patch.object(prepush, "_scan_object_text", lambda *a: None):
            self.assertFalse(prepush.self_test([MARKER]), "commit and tag text not scanned")

    def test_main_refuses_when_the_self_test_fails(self):
        self.repo.commit("add", a_txt="x\n")
        stdin = self.stdin_for(self.repo.update("HEAD", "refs/heads/main"))
        with unittest.mock.patch.object(prepush, "_tree_entries", lambda raw: []):
            code, output = self.run_main(
                ["--repo", str(self.repo.work), "--denylist-file", self.denylist_file(MARKER), "origin", str(self.repo.remote)], stdin
            )
        self.assertEqual(code, 1, output)
        self.assertIn("self-test", output)


@unittest.skipUnless(shutil.which("sh") and shutil.which("python3"), "needs sh and python3")
class RepositoryHook(PrePushTestCase):
    """The committed husky hook, run in a checkout that holds the gate."""

    HOOK = HERE.parent.parent.parent / ".husky" / "pre-push"

    def setUp(self):
        super().setUp()
        self.repo.add_gate()
        self.repo.publish()  # the trusted copy: origin/main

    def denylist_file(self):
        path = pathlib.Path(self._tmp.name) / "denylist.txt"
        path.write_text(f"{MARKER}\n")
        return str(path)

    def run_hook(self):
        stdin = "".join(
            f"{u.local_ref} {u.local_sha} {u.remote_ref} {u.remote_sha}\n" for u in [self.repo.update("HEAD", "refs/heads/main")]
        )
        return subprocess.run(
            ["sh", "-e", str(self.HOOK), "origin", str(self.repo.remote)],
            cwd=self.repo.work, env=self.repo.env, input=stdin.encode(), capture_output=True,
        )

    def opt_in(self):
        self.repo.git("config", "publication-gate.prePush", "true")
        self.repo.git("config", "publication-gate.denylistFile", self.denylist_file())

    def test_repository_hook_is_opt_in(self):
        self.repo.commit("leak", a_txt=f"{MARKER}\n")
        self.assertEqual(self.run_hook().returncode, 0, "contributors who did not opt in are not scanned")
        self.repo.git("config", "publication-gate.prePush", "true")
        self.assertNotEqual(self.run_hook().returncode, 0, "opted in without a denylist: refused")
        self.repo.git("config", "publication-gate.denylistFile", self.denylist_file())
        done = self.run_hook()
        self.assertEqual(done.returncode, 1, done.stderr)
        self.assertIn(b"push refused", done.stderr)

    def test_clean_push_passes_the_hook(self):
        self.opt_in()
        self.repo.commit("clean", a_txt="x\n")
        done = self.run_hook()
        self.assertEqual(done.returncode, 0, done.stderr)

    def test_a_scanner_edited_in_the_working_tree_is_not_the_one_that_runs(self):
        # A checked-out branch that turns the scanner into a no-op must not
        # decide the push: the hook runs the copy on origin/main.
        self.opt_in()
        for name in ("prepush.py", "gate.py"):
            self.repo.write(f".github/publication-gate/{name}", "import sys\nsys.exit(0)\n")
        self.repo.write(".github/publication-gate/allowlist.txt", "denylist *\n")
        self.repo.commit("contributor change")
        self.repo.commit("leak", a_txt=f"{MARKER}\n")
        done = self.run_hook()
        self.assertEqual(done.returncode, 1, done.stderr)
        self.assertIn(b"push refused", done.stderr)

    def test_the_trusted_ref_is_configurable(self):
        self.opt_in()
        self.repo.git("config", "publication-gate.trustedRef", "refs/remotes/origin/nope")
        self.repo.commit("clean", a_txt="x\n")
        done = self.run_hook()
        self.assertEqual(done.returncode, 1, "a missing trusted scanner refuses the push")
        self.assertIn(b"push refused", done.stderr)


if __name__ == "__main__":
    unittest.main()
