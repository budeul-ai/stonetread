"""Exercise publication guards offline. No network, credentials, or real refs."""

import hashlib
import io
import json
import os
import subprocess
import tempfile
import unittest
from contextlib import chdir
from pathlib import Path
from unittest.mock import patch

import check_registries
import publish_crates as crates
import verify


class AuthorizationTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.bin = Path(tmp.name)
        self.env = {
            "PATH": str(self.bin) + os.pathsep + os.defpath,
            "GITHUB_OUTPUT": str(self.bin / "output"),
            "GITHUB_REPOSITORY": "budeul-ai/stonetread",
            "GITHUB_EVENT_NAME": "push",
            "GITHUB_REF": "refs/tags/v0.1.0",
            "GITHUB_REF_PROTECTED": "true",
            "GITHUB_SHA": "a" * 40,
        }
        self.stub(
            "git",
            """
case "$1" in
    rev-parse) echo "${TAG_COMMIT:-$GITHUB_SHA}" ;;
    merge-base) test "$*" = "merge-base --is-ancestor $GITHUB_SHA origin/main" && test -z "${NOT_ON_MAIN:-}" ;;
    *) exit 2 ;;
esac""",
        )
        self.stub(
            "gh",
            """
case "$*" in
    *ci.yml/runs*"branch=main"*"event=push"*"head_sha=$GITHUB_SHA"*) echo "${CI_RESULT:-success}" ;;
    *docs.yml/runs*"branch=main"*"event=push"*"head_sha=$GITHUB_SHA"*) echo "${DOCS_RESULT:-success}" ;;
    *compatibility.yml/runs*"branch=main"*"event=push"*"head_sha=$GITHUB_SHA"*) echo "${API_RESULT:-success}" ;;
    *) exit 2 ;;
esac""",
        )

    def stub(self, name, body):
        path = self.bin / name
        path.write_text("#!/bin/sh\n" + body + "\n")
        path.chmod(0o755)

    def authorize(self, **changes):
        result = subprocess.run(
            [Path(__file__).with_name("authorize.sh"), "0.1.0"],
            check=False,
            env=self.env | changes,
            capture_output=True,
            text=True,
        )
        return result.returncode == 0

    def test_verification_does_not_require_a_tag_or_registry_access(self):
        self.stub("gh", "exit 1")
        for ref in ["refs/heads/feature", "refs/tags/v0.1.0"]:
            self.assertTrue(self.authorize(GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_REF=ref))
            self.assertFalse((self.bin / "output").exists())

    def test_protected_tag_push_with_successful_checks_enables_publishing(self):
        self.assertTrue(self.authorize())
        self.assertEqual((self.bin / "output").read_text(), "publish=true\n")

    def test_tag_can_arrive_while_main_checks_are_running(self):
        self.stub("sleep", 'touch "$GITHUB_OUTPUT.waited"')
        self.stub("gh", 'if test -f "$GITHUB_OUTPUT.waited"; then echo success; else echo in_progress; fi')
        self.assertTrue(self.authorize())
        self.assertTrue((self.bin / "output.waited").exists())
        self.assertEqual((self.bin / "output").read_text(), "publish=true\n")

    def test_each_missing_condition_blocks_publication(self):
        for change in [
            {"GITHUB_EVENT_NAME": "pull_request"},
            {"GITHUB_EVENT_NAME": "release"},
            {"GITHUB_REPOSITORY": "fork/stonetread"},
            {"GITHUB_REF_PROTECTED": "false"},
            {"GITHUB_REF": "refs/heads/v0.1.0"},
            {"GITHUB_REF": "refs/tags/v0.1.1"},
            {"TAG_COMMIT": "b" * 40},
            {"NOT_ON_MAIN": "1"},
            {"CI_RESULT": "failure"},
            {"DOCS_RESULT": "null"},
            {"API_RESULT": "cancelled"},
        ]:
            with self.subTest(change=change):
                self.assertFalse(self.authorize(**change))
                self.assertFalse((self.bin / "output").exists())

    def test_cannot_verify_an_unknown_ci_state(self):
        self.stub("gh", "exit 1")
        self.assertFalse(self.authorize())


class CratePublishingTests(unittest.TestCase):
    def test_initial_quota_and_retries(self):
        first = list(crates.batches("0.1.0", verify.CRATES))
        self.assertEqual([delay for delay, _ in first], [0, 610, 610, 610])
        self.assertEqual([len(group) for _, group in first], [5, 1, 1, 1])
        self.assertEqual(first[-1][1], ["stonetread"])
        self.assertEqual({name for _, group in first for name in group}, verify.CRATES)
        self.assertEqual(list(crates.batches("0.1.0", {"stonetread"})), [(610, ["stonetread"])])
        self.assertEqual(list(crates.batches("0.1.0", set())), [])
        self.assertEqual(list(crates.batches("0.1.1", verify.CRATES)), [(0, sorted(verify.CRATES))])

    @patch.object(crates, "pending", return_value={"stonetread-core"})
    @patch.object(subprocess, "run")
    @patch.dict(os.environ, GITHUB_REF="refs/tags/v0.1.0", CARGO_REGISTRY_TOKEN="test-only")
    def test_repack_mismatch_stops_before_upload(self, run, _pending):
        with tempfile.TemporaryDirectory() as tmp, chdir(tmp):
            verified = Path("verified")
            package = Path("target/package")
            verified.mkdir()
            package.mkdir(parents=True)
            file = "stonetread-core-0.1.0.crate"
            (package / file).write_bytes(b"changed")
            (verified / file).write_bytes(b"checked")
            with patch.object(verify, "version", return_value="0.1.0"), self.assertRaisesRegex(
                SystemExit, "Repackaged bytes differ"
            ):
                crates.publish(verified)
            run.assert_called_once_with(
                ["cargo", "package", "--locked", "--no-verify", "-p", "stonetread-core"], check=True
            )
            self.assertNotIn("CARGO_REGISTRY_TOKEN", os.environ)

    @patch("builtins.print")
    @patch.object(crates, "existing")
    def test_resume_only_matching_live_archives(self, existing, _print):
        with tempfile.TemporaryDirectory() as tmp:
            for name in verify.CRATES:
                (Path(tmp) / f"{name}-0.1.0.crate").write_bytes(name.encode())
            existing.side_effect = lambda name, _: None if name == "stonetread" else {
                "cksum": hashlib.sha256(name.encode()).hexdigest(), "yanked": False,
            }
            self.assertEqual(crates.pending(Path(tmp), "0.1.0"), {"stonetread"})
            existing.side_effect = None
            for yanked, digest in [(False, "mismatch"), (True, hashlib.sha256(b"stonetread").hexdigest())]:
                existing.return_value = {"cksum": digest, "yanked": yanked}
                with self.assertRaisesRegex(SystemExit, "Conflicting release"):
                    crates.pending(Path(tmp), "0.1.0")


class RegistryChecks(unittest.TestCase):
    @patch.object(check_registries, "urlopen")
    def test_wait_for_all_python_files_and_reject_conflicts(self, get):
        files = []
        with tempfile.TemporaryDirectory() as tmp:
            for i in range(7):
                name = f"artifact-{i}"
                (Path(tmp) / name).write_bytes(name.encode())
                files.append({
                    "filename": name,
                    "digests": {"sha256": hashlib.sha256(name.encode()).hexdigest()},
                    "yanked": False,
                })

            index = [{"filename": row["filename"], "hashes": row["digests"], "yanked": False}
                     for row in files]

            def matches(rows, listed=index):
                get.side_effect = [
                    io.BytesIO(json.dumps({"urls": rows}).encode()),
                    io.BytesIO(json.dumps({"files": listed}).encode()),
                ]
                return check_registries.pypi_matches(Path(tmp), "0.1.0")

            self.assertTrue(matches(files))
            request = get.call_args.args[0]
            self.assertEqual(request.full_url, "https://pypi.org/simple/stonetread/")
            self.assertEqual(request.get_header("Accept"), "application/vnd.pypi.simple.v1+json")
            self.assertTrue(matches(files, [*index, {"filename": "unrelated-version"}]))
            self.assertFalse(matches(files, index[:-1]))
            for change in [{"yanked": True}, {"yanked": "withdrawn"}, {"hashes": {"sha256": "changed"}}]:
                with self.assertRaisesRegex(SystemExit, "Unexpected PyPI installer artifact"):
                    matches(files, [index[0] | change, *index[1:]])
            self.assertFalse(matches(files[:-1]))
            for change in [{"yanked": True}, {"filename": "unverified"}, {"digests": {"sha256": "changed"}}]:
                with self.assertRaisesRegex(SystemExit, "Unexpected PyPI artifact"):
                    matches([files[0] | change, *files[1:]])

    @patch.object(subprocess, "run")
    def test_registry_consumer_cannot_fall_back_to_local_sources(self, run):
        with tempfile.TemporaryDirectory() as tmp:
            app = Path(tmp)
            verify.rust_consumer(app, "0.1.0")
            manifest = verify.read_toml(app / "Cargo.toml")
            self.assertNotIn("patch", manifest)
            self.assertEqual(manifest["dependencies"]["st"]["version"], "=0.1.0")
            self.assertNotIn("path", manifest["dependencies"]["st"])
            self.assertEqual(run.call_args.args[0], ["cargo", "run"])


class ArchiveTests(unittest.TestCase):
    def test_unsafe_paths_and_private_material_are_rejected(self):
        for name in [
            "/etc/passwd",
            "../outside",
            "app/.env.local",
            "a/__pycache__/a.pyc",
            "tests/js/package-lock.json",
            "crate/AGENTS.md",
        ]:
            with self.subTest(name=name), self.assertRaises(SystemExit):
                verify.inspect_member(name, b"")
        headers = [
            b"-----BEGIN " + kind + b"PRIVATE KEY-----"
            for kind in (b"", b"OPENSSH ", b"RSA ", b"EC ", b"ENCRYPTED ")
        ]
        for data in [b"file:///Users/someone/code", b"/home/runner/repo", *headers]:
            with self.subTest(data=data), self.assertRaises(SystemExit):
                verify.inspect_member("lib.so", data)

    def test_missing_or_extra_distributions_fail_before_reading_them(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            (folder / "unexpected.whl").touch()
            with self.assertRaisesRegex(SystemExit, "unexpected.whl"):
                verify.python_packages(folder, "all")
