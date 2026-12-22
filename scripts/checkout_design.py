#!/usr/bin/env python3
"""Materialize the AgentDesign checkout pinned by scripts/design.lock.

Used by CI (no sibling checkout exists there) and optionally locally. Prints the
path of the checkout on success. Fails loudly if the pinned commit cannot be
fetched so a drifted design baseline never silently degrades to "skipped".

Safety (MR868-010/014/015): never deletes or overwrites a directory it did not
create; re-verifies the remote URL from the lock file before every fetch; and
checks the commit out into a dedicated clean work tree so local modifications in
a cached clone can never be mistaken for the pinned version.
"""
import argparse
import json
import os
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
LOCK = Path(__file__).resolve().parent / "design.lock"
# Marker written only by this script; a directory without it is not ours.
MARKER = ".design-checkout-owned"


def git(*a, cwd=None):
    return subprocess.run(["git", *a], cwd=cwd, capture_output=True, text=True)


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--dest", type=Path, default=ROOT / "tmp" / "design-checkout",
                    help="cache clone location (bare-ish; only the pinned commit is fetched)")
    ap.add_argument("--depth", type=int, default=50, help="initial fetch depth; falls back to full fetch")
    args = ap.parse_args(argv)
    lock = tomllib.loads(LOCK.read_text(encoding="utf-8"))
    repo, commit = lock["repository"], lock["commit"]
    dest = args.dest.resolve()

    # Refuse to touch a non-empty directory we do not own.
    if dest.exists() and any(dest.iterdir()) and not (dest / MARKER).is_file():
        print(f"refusing to use {dest}: non-empty and not created by this script", file=sys.stderr)
        return 2
    dest.mkdir(parents=True, exist_ok=True)
    (dest / MARKER).write_text(json.dumps({"repo": repo, "commit": commit}) + "\n", encoding="utf-8")

    if not (dest / ".git").exists():
        r = git("init", "-q", str(dest))
        if r.returncode:
            print(r.stderr, file=sys.stderr); return 2
    # Always align the remote with the lock file (MR868-015).
    current = git("remote", "get-url", "origin", cwd=dest)
    if current.returncode != 0 or current.stdout.strip() != repo:
        if current.returncode == 0:
            git("remote", "set-url", "origin", repo, cwd=dest)
        else:
            git("remote", "add", "origin", repo, cwd=dest)

    have = git("cat-file", "-e", f"{commit}^{{commit}}", cwd=dest).returncode == 0
    if not have:
        r = git("fetch", "-q", "--depth", str(args.depth), "origin", commit, cwd=dest)
        if r.returncode:
            r = git("fetch", "-q", "origin", cwd=dest)
            if r.returncode:
                print(r.stderr, file=sys.stderr); return 2

    # Dedicated clean work tree (MR868-014): the cache clone is never used as
    # the design root, so stray edits there cannot leak into the gate.
    wt = Path(tempfile.mkdtemp(prefix="design-root-", dir=dest.parent))
    r = git("worktree", "add", "--detach", "--quiet", str(wt), commit, cwd=dest)
    if r.returncode:
        print(r.stderr, file=sys.stderr); return 2
    status = git("status", "--porcelain", cwd=wt)
    if status.returncode or status.stdout.strip():
        print("design work tree is not clean at the pinned commit", file=sys.stderr)
        return 2
    print(wt)
    return 0


if __name__ == "__main__":
    sys.exit(main())
