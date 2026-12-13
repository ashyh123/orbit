#!/usr/bin/env python3
"""Keep agent worktrees short-lived and the primary checkout clean.

The rules live in .agents/rules/git-worktrees.md. This script enforces them:

  new NAME     fetch, then add ../<repo>-NAME on branch NAME from origin/main
  status       one line per worktree: branch, behind/ahead of origin/main,
               uncommitted files, and whether origin/main already has it
  prune        remove worktrees (and their local branches) that origin/main
               already has and that have nothing uncommitted; dry run unless
               --yes
  check-commit exit 1 when committing on the default branch in the primary
               checkout (used by scripts/git-hooks/pre-commit)
"""

from __future__ import annotations

import argparse
import os
import pathlib
import subprocess
import sys
from dataclasses import dataclass

BASE = "origin/main"
DEFAULT_BRANCHES = {"main", "master"}
ALLOW_ENV = "SEDNA_ALLOW_MAIN_COMMIT"


def git(*args: str, cwd: pathlib.Path | None = None, check: bool = True) -> str:
    out = subprocess.run(
        ["git", *args], cwd=cwd, capture_output=True, text=True, check=False
    )
    if check and out.returncode != 0:
        raise SystemExit(f"git {' '.join(args)} failed: {out.stderr.strip()}")
    return out.stdout.strip()


def is_primary_checkout(cwd: pathlib.Path) -> bool:
    """The primary checkout's git dir is the common dir; a linked worktree's is not."""
    git_dir = pathlib.Path(git("rev-parse", "--absolute-git-dir", cwd=cwd))
    common = pathlib.Path(git("rev-parse", "--git-common-dir", cwd=cwd))
    if not common.is_absolute():
        common = (cwd / common).resolve()
    return git_dir.resolve() == common.resolve()


def current_branch(cwd: pathlib.Path) -> str:
    return git("branch", "--show-current", cwd=cwd, check=False)


def check_commit(cwd: pathlib.Path) -> int:
    if os.environ.get(ALLOW_ENV) == "1":
        return 0
    branch = current_branch(cwd)
    if branch in DEFAULT_BRANCHES and is_primary_checkout(cwd):
        print(
            f"Refusing to commit on '{branch}' in the primary checkout.\n"
            "Work in a worktree instead: just wt-new <name>\n"
            f"(A release commit on {branch} may set {ALLOW_ENV}=1.)",
            file=sys.stderr,
        )
        return 1
    return 0


@dataclass
class Worktree:
    path: pathlib.Path
    branch: str  # "" when detached
    head: str
    primary: bool


def parse_worktrees(porcelain: str) -> list[Worktree]:
    trees: list[Worktree] = []
    path = head = branch = ""
    for line in porcelain.splitlines() + [""]:
        if line.startswith("worktree "):
            path = line[len("worktree "):]
        elif line.startswith("HEAD "):
            head = line[len("HEAD "):]
        elif line.startswith("branch "):
            branch = line[len("branch "):].removeprefix("refs/heads/")
        elif not line and path:
            trees.append(Worktree(pathlib.Path(path), branch, head, primary=not trees))
            path = head = branch = ""
    return trees


def contained_in_base(head: str, cwd: pathlib.Path) -> bool:
    """True when BASE already has this commit, merged or squashed: merging it
    into BASE would leave BASE's tree unchanged."""
    if subprocess.run(
        ["git", "merge-base", "--is-ancestor", head, BASE], cwd=cwd, check=False
    ).returncode == 0:
        return True
    merged = subprocess.run(
        ["git", "merge-tree", "--write-tree", BASE, head],
        cwd=cwd, capture_output=True, text=True, check=False,
    )
    if merged.returncode != 0:
        return False
    return merged.stdout.split("\n", 1)[0] == git("rev-parse", f"{BASE}^{{tree}}", cwd=cwd)


def dirty_count(path: pathlib.Path) -> int:
    if not path.exists():
        return -1
    out = git("status", "--porcelain", cwd=path, check=False)
    return len([l for l in out.splitlines() if l.strip()])


@dataclass
class Row:
    tree: Worktree
    behind: int
    ahead: int
    dirty: int
    merged: bool

    @property
    def prunable(self) -> bool:
        return not self.tree.primary and self.dirty == 0 and self.merged


def rows(cwd: pathlib.Path) -> list[Row]:
    out = []
    for tree in parse_worktrees(git("worktree", "list", "--porcelain", cwd=cwd)):
        counts = git("rev-list", "--left-right", "--count", f"{BASE}...{tree.head}", cwd=cwd)
        behind, ahead = (int(n) for n in counts.split())
        out.append(Row(tree, behind, ahead, dirty_count(tree.path),
                       contained_in_base(tree.head, cwd)))
    return out


def row_notes(r: Row) -> list[str]:
    notes = []
    if r.tree.primary:
        notes.append("primary")
        if r.dirty > 0:
            notes.append("UNCOMMITTED IN PRIMARY")
        if r.behind:
            notes.append("pull --ff-only")
    if r.dirty == -1:
        notes.append("missing folder: git worktree prune")
    if r.prunable:
        notes.append("merged, can prune")
    elif not r.tree.primary and r.behind > 50:
        notes.append("stale base: rebase onto origin/main")
    return notes


def status(cwd: pathlib.Path) -> int:
    problems = 0
    for r in rows(cwd):
        name = r.tree.branch or f"(detached {r.tree.head[:7]})"
        notes = row_notes(r)
        problems += "UNCOMMITTED IN PRIMARY" in notes
        print(f"{name:42} -{r.behind:<4} +{r.ahead:<4} dirty={max(r.dirty, 0):<4} "
              f"{' · '.join(notes):40} {r.tree.path}")
    return 1 if problems else 0


def prune(cwd: pathlib.Path, yes: bool) -> int:
    targets = [r for r in rows(cwd) if r.prunable]
    for r in targets:
        print(("removing " if yes else "would remove ") + f"{r.tree.path} ({r.tree.branch or 'detached'})")
        if yes:
            git("worktree", "remove", str(r.tree.path), cwd=cwd)
            if r.tree.branch:
                git("branch", "-D", r.tree.branch, cwd=cwd)
    if not yes and targets:
        print("Run again with --yes to remove them.")
    return 0


def new(cwd: pathlib.Path, name: str) -> int:
    primary =parse_worktrees(git("worktree", "list", "--porcelain", cwd=cwd))[0].path
    if dirty_count(primary) > 0:
        raise SystemExit(f"{primary} has uncommitted changes. Commit them on a branch first.")
    git("fetch", "origin", "--prune", cwd=cwd)
    target = primary.parent / f"{primary.name}-{name.replace('/', '-')}"
    git("worktree", "add", "-b", name, str(target), BASE, cwd=cwd)
    vendor = primary / "vendor" / "zed"
    if vendor.exists() and not (target / "vendor" / "zed").exists():
        (target / "vendor").mkdir(exist_ok=True)
        (target / "vendor" / "zed").symlink_to(vendor)
    print(target)
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="cmd", required=True)
    sub.add_parser("status")
    p = sub.add_parser("prune")
    p.add_argument("--yes", action="store_true")
    n = sub.add_parser("new")
    n.add_argument("name")
    sub.add_parser("check-commit")
    args = parser.parse_args(argv)
    cwd = pathlib.Path.cwd()
    if args.cmd == "check-commit":
        return check_commit(cwd)
    if args.cmd == "status":
        return status(cwd)
    if args.cmd == "prune":
        return prune(cwd, args.yes)
    return new(cwd, args.name)


if __name__ == "__main__":
    sys.exit(main())
