"""Tests for scripts/worktrees.py against throwaway git repositories."""

from __future__ import annotations

import io
import os
import pathlib
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from unittest import mock

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import worktrees  # noqa: E402


def run(cwd: pathlib.Path, *args: str) -> str:
    return subprocess.run(
        ["git", *args], cwd=cwd, check=True, capture_output=True, text=True
    ).stdout.strip()


class Repo:
    """origin (bare) plus a primary clone whose origin/main is up to date."""

    def __init__(self, root: pathlib.Path):
        self.origin = root / "origin.git"
        self.primary = root / "repo"
        run(root, "init", "-q", "--bare", "-b", "main", str(self.origin))
        run(root, "clone", "-q", str(self.origin), str(self.primary))
        for key, value in (("user.name", "t"), ("user.email", "t@example.com"),
                           ("commit.gpgsign", "false")):
            run(self.primary, "config", key, value)
        self.commit(self.primary, "a.txt", "one")
        run(self.primary, "push", "-q", "origin", "main")
        run(self.primary, "fetch", "-q")

    def commit(self, cwd: pathlib.Path, name: str, text: str) -> None:
        (cwd / name).write_text(text)
        run(cwd, "add", name)
        run(cwd, "-c", "core.hooksPath=/dev/null", "commit", "-q", "-m", name)

    def worktree(self, branch: str) -> pathlib.Path:
        path = self.primary.parent / f"wt-{branch}"
        run(self.primary, "worktree", "add", "-q", "-b", branch, str(path), "origin/main")
        return path


class WorktreesTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(os.path.realpath(self._tmp.name))
        self.repo = Repo(self.root)

    def tearDown(self):
        self._tmp.cleanup()

    def test_commit_on_main_is_refused_only_in_the_primary_checkout(self):
        self.assertEqual(worktrees.check_commit(self.repo.primary), 1)
        wt = self.repo.worktree("feature")
        self.assertEqual(worktrees.check_commit(wt), 0)
        run(self.repo.primary, "switch", "-q", "-c", "topic")
        self.assertEqual(worktrees.check_commit(self.repo.primary), 0)

    def test_release_commit_on_main_can_opt_in(self):
        with mock.patch.dict(os.environ, {worktrees.ALLOW_ENV: "1"}):
            self.assertEqual(worktrees.check_commit(self.repo.primary), 0)

    def test_squash_merged_branch_counts_as_merged(self):
        wt = self.repo.worktree("feature")
        self.repo.commit(wt, "b.txt", "two")
        head = run(wt, "rev-parse", "HEAD")
        self.assertFalse(worktrees.contained_in_base(head, self.repo.primary))
        # Squash the same change onto main as a different commit.
        (self.repo.primary / "b.txt").write_text("two")
        run(self.repo.primary, "add", "b.txt")
        run(self.repo.primary, "-c", "core.hooksPath=/dev/null", "commit", "-q", "-m", "squash")
        run(self.repo.primary, "push", "-q", "origin", "main")
        run(self.repo.primary, "fetch", "-q")
        self.assertTrue(worktrees.contained_in_base(head, self.repo.primary))

    def test_prune_removes_only_clean_merged_worktrees(self):
        done = self.repo.worktree("done")
        busy = self.repo.worktree("busy")
        (busy / "wip.txt").write_text("not committed")
        open_work = self.repo.worktree("open")
        self.repo.commit(open_work, "c.txt", "three")
        with redirect_stdout(io.StringIO()):
            worktrees.prune(self.repo.primary, yes=False)
        self.assertTrue(done.exists())
        with redirect_stdout(io.StringIO()):
            worktrees.prune(self.repo.primary, yes=True)
        self.assertFalse(done.exists())
        self.assertTrue(busy.exists())
        self.assertTrue(open_work.exists())
        self.assertNotIn("done", run(self.repo.primary, "branch", "--list", "done"))

    def test_status_flags_uncommitted_work_in_the_primary_checkout(self):
        with redirect_stdout(io.StringIO()):
            self.assertEqual(worktrees.status(self.repo.primary), 0)
        (self.repo.primary / "a.txt").write_text("edited on main")
        out = io.StringIO()
        with redirect_stdout(out):
            self.assertEqual(worktrees.status(self.repo.primary), 1)
        self.assertIn("UNCOMMITTED IN PRIMARY", out.getvalue())

    def test_new_refuses_while_the_primary_checkout_is_dirty(self):
        (self.repo.primary / "a.txt").write_text("edited on main")
        with self.assertRaises(SystemExit):
            worktrees.new(self.repo.primary, "x")
        (self.repo.primary / "a.txt").write_text("one")
        with redirect_stdout(io.StringIO()):
            worktrees.new(self.repo.primary, "x")
        self.assertTrue((self.root / "repo-x").exists())
        self.assertEqual(run(self.root / "repo-x", "branch", "--show-current"), "x")


if __name__ == "__main__":
    unittest.main()
