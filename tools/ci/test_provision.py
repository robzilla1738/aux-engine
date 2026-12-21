"""Offline integration tests for strict corpus and oracle verification."""

import hashlib
from io import BytesIO
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from zipfile import ZipFile, ZipInfo


SCRIPT = Path(__file__).resolve().with_name("provision-corpora.ts")


def snapshot(root):
    """Include the Git index, executable bits and symbolic links in the check."""
    state = {}
    for path in root.rglob("*"):
        info = path.lstat()
        if path.is_symlink():
            contents = os.readlink(path)
        else:
            contents = path.read_bytes() if path.is_file() else None
        state[path.relative_to(root)] = (info.st_mode, info.st_mtime_ns, contents)
    return state


class ProvisionTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.data = self.root / "corpora"
        self.corpus = self.data / "sample"
        self.corpus.mkdir(parents=True)
        self.env = dict(os.environ, GIT_ALLOW_PROTOCOL="file", GIT_CONFIG_GLOBAL=os.devnull,
                        GIT_CONFIG_NOSYSTEM="1", PATH=f"{self.root}{os.pathsep}{os.environ['PATH']}")
        for command in ("curl", "unzip", "ditto"):
            trap = self.root / command
            trap.write_text('#!/bin/sh\necho "$0" >> unexpected-command\nexit 1\n')
            trap.chmod(0o755)

        def git(*args):
            return subprocess.check_output(["git", *args], cwd=self.corpus, env=self.env, text=True).strip()

        git("init", "-q")
        sample = self.corpus / "fixture"
        sample.write_text("pinned data")
        git("add", "fixture")
        git("-c", "user.name=Fixture", "-c", "user.email=test@example.invalid", "commit", "-qm", "fixture")
        self.revision = git("rev-parse", "HEAD")
        # Force an index refresh if Git's optional locks are accidentally enabled.
        os.utime(sample, (1, 1))
        self.platform = subprocess.check_output(
            ["node", "-p", "process.platform + '-' + process.arch"], text=True,
        ).strip()

    def declare_patch(self, rel_path, *, reason="documented divergence", digest=None):
        target = self.corpus / rel_path
        sha = digest or hashlib.sha256(target.read_bytes()).hexdigest()
        (self.root / "corpus-local-patches.toml").write_text(
            '[[patch]]\ncorpus = "sample"\npath = "%s"\nsha256 = "%s"\nreason = "%s"\n'
            % (rel_path, sha, reason)
        )

    def verify(self, oracles="", *, revision=None, corpus="sample", failures=0):
        (self.root / "corpus-pins.toml").write_text(
            f'[corpus.{corpus}]\nurl = "file:///unused"\nrevision = "{revision or self.revision}"\n'
            + oracles
        )
        before = snapshot(self.data)
        result = subprocess.run(
            ["node", SCRIPT, "--verify-only", "--corpora-root", self.data, "--out", "report.json"],
            cwd=self.root, env=self.env, capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(snapshot(self.data), before)
        self.assertFalse((self.root / "unexpected-command").exists())
        self.assertEqual(result.returncode, int(failures > 0), result.stderr)
        report = json.loads((self.root / "report.json").read_text())
        self.assertEqual(report["failures"], failures, result.stderr)
        return report

    def oracle(self, name):
        directory = self.data / "oracles" / name / "1"
        directory.mkdir(parents=True)
        archive = BytesIO()
        with ZipFile(archive, "w") as package:
            executable = ZipInfo("browser")
            executable.external_attr = 0o100755 << 16
            package.writestr(executable, b"pinned binary")
            link = ZipInfo("alias")
            link.external_attr = 0o120777 << 16
            package.writestr(link, b"browser")
        digest = hashlib.sha256(archive.getvalue()).hexdigest()
        if name == "marker-only":
            (directory / "digest.txt").write_text(digest)
        else:
            if name == "stale-zip":
                archive.write(b"stale")
            (directory / "download.zip").write_bytes(archive.getvalue())
            if name != "missing":
                binary = directory / "browser"
                binary.write_bytes(b"changed" if name == "modified" else b"pinned binary")
                binary.chmod(0o644 if name == "not-executable" else 0o755)
            (directory / "alias").symlink_to("other" if name == "wrong-link" else "browser")
        return (
            f'[oracle.{name}]\nengine = "browser"\nversion = "1"\nprovision = "download"\n'
            f'url-{self.platform} = "file:///unused"\nsha256-{self.platform} = "{digest}"\n'
        )

    def test_clean_installation_needs_no_marker(self):
        report = self.verify(self.oracle("clean"))
        self.assertEqual(report["corpora"][0]["status"], "verified")
        self.assertEqual(report["oracles"][0]["status"], "verified")

    def test_corrupt_installations_are_rejected_without_repair(self):
        cases = ["marker-only", "stale-zip", "missing", "modified", "not-executable", "wrong-link"]
        report = self.verify("".join(map(self.oracle, cases)), failures=len(cases))
        self.assertEqual([row["name"] for row in report["oracles"] if row["status"] == "failed"], cases)
        self.assertEqual(report["corpora"][0]["status"], "verified")

    def test_missing_stale_and_dirty_corpora_are_rejected_without_repair(self):
        report = self.verify(corpus="absent", failures=1)
        self.assertIn("absent", report["corpora"][0]["detail"])
        report = self.verify(revision="f" * 40, failures=1)
        self.assertIn("does not match", report["corpora"][0]["detail"])
        (self.corpus / "fixture").write_text("changed")
        report = self.verify(failures=1)
        self.assertIn("undeclared local change", report["corpora"][0]["detail"])

    def test_declared_local_patches_are_accepted_at_their_digest(self):
        (self.corpus / "fixture").write_text("changed")
        self.declare_patch("fixture")
        report = self.verify()
        self.assertEqual(report["corpora"][0]["status"], "verified")
        self.assertIn("declared local patches: fixture", report["corpora"][0]["detail"])

    def test_a_drifted_declared_patch_is_rejected(self):
        (self.corpus / "fixture").write_text("changed")
        self.declare_patch("fixture")
        (self.corpus / "fixture").write_text("drifted again")
        report = self.verify(failures=1)
        self.assertIn("drifted", report["corpora"][0]["detail"])

    def test_a_patch_declared_for_another_corpus_does_not_count(self):
        (self.corpus / "fixture").write_text("changed")
        self.declare_patch("fixture")
        (self.root / "corpus-local-patches.toml").write_text(
            (self.root / "corpus-local-patches.toml").read_text().replace('corpus = "sample"', 'corpus = "other"')
        )
        report = self.verify(failures=1)
        self.assertIn("undeclared local change", report["corpora"][0]["detail"])

    def test_provisioning_applies_declared_patches_to_a_clean_checkout(self):
        payload = b"patched data"
        digest = hashlib.sha256(payload).hexdigest()
        payload_dir = self.root / "tools" / "ci" / "corpus-patches" / "sample"
        payload_dir.mkdir(parents=True)
        (payload_dir / "fixture").write_bytes(payload)
        self.declare_patch("fixture", digest=digest)
        (self.root / "corpus-pins.toml").write_text(
            f'[corpus.sample]\nurl = "file:///unused"\nrevision = "{self.revision}"\n'
        )
        result = subprocess.run(
            ["node", SCRIPT, "--corpora-root", self.data, "--out", "report.json"],
            cwd=self.root, env=self.env, capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads((self.root / "report.json").read_text())
        self.assertEqual(report["failures"], 0, result.stderr)
        self.assertEqual(report["corpora"][0]["status"], "verified")
        self.assertIn("declared local patches: fixture", report["corpora"][0]["detail"])
        self.assertEqual((self.corpus / "fixture").read_bytes(), payload)
        # Re-running verify-only accepts the applied digest and does not rewrite it.
        verified = self.verify()
        self.assertEqual(verified["failures"], 0)

    def test_declared_patch_payload_missing_fails_provisioning(self):
        self.declare_patch("fixture", digest="0" * 64)
        (self.root / "corpus-pins.toml").write_text(
            f'[corpus.sample]\nurl = "file:///unused"\nrevision = "{self.revision}"\n'
        )
        result = subprocess.run(
            ["node", SCRIPT, "--corpora-root", self.data, "--out", "report.json"],
            cwd=self.root, env=self.env, capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(result.returncode, 1, result.stderr)
        report = json.loads((self.root / "report.json").read_text())
        self.assertIn("payload missing", report["corpora"][0]["detail"])
