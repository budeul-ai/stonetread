"""Exercise publication guards offline. No network, credentials, or real refs."""

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

import verify


class AuthorizationTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.bin = Path(tmp.name)
        self.env = {
            "PATH": str(self.bin) + os.pathsep + os.defpath,
            "OPERATION": "publish",
            "CONFIRM": "v0.1.0",
            "GITHUB_REPOSITORY": "budeul-ai/stonetread",
            "GITHUB_EVENT_NAME": "workflow_dispatch",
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
        self.assertTrue(self.authorize(OPERATION="verify", GITHUB_REF="refs/heads/feature", CONFIRM=""))

    def test_confirmed_protected_tag_and_two_successful_checks(self):
        self.assertTrue(self.authorize())

    def test_each_missing_condition_blocks_publication(self):
        for change in [
            {"OPERATION": "upload"},
            {"CONFIRM": ""},
            {"CONFIRM": "v0.1.1"},
            {"GITHUB_EVENT_NAME": "push"},
            {"GITHUB_REPOSITORY": "fork/stonetread"},
            {"GITHUB_REF_PROTECTED": "false"},
            {"GITHUB_REF": "refs/heads/v0.1.0"},
            {"GITHUB_REF": "refs/tags/v0.1.1"},
            {"TAG_COMMIT": "b" * 40},
            {"NOT_ON_MAIN": "1"},
            {"CI_RESULT": "failure"},
            {"DOCS_RESULT": "null"},
        ]:
            with self.subTest(change=change):
                self.assertFalse(self.authorize(**change))

    def test_cannot_verify_an_unknown_ci_state(self):
        self.stub("gh", "exit 1")
        self.assertFalse(self.authorize())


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
        for data in [b"file:///Users/someone/code", b"/home/runner/repo", b"-----BEGIN PRIVATE KEY-----"]:
            with self.subTest(data=data), self.assertRaises(SystemExit):
                verify.inspect_member("lib.so", data)

    def test_missing_or_extra_distributions_fail_before_reading_them(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            (folder / "unexpected.whl").touch()
            with self.assertRaisesRegex(SystemExit, "unexpected.whl"):
                verify.python_packages(folder, "all")
