#!/usr/bin/env python3
"""Materialize the AgentDesign checkout pinned by scripts/design.lock.

Used by CI (no sibling checkout exists there) and optionally locally. Prints the
path of the checkout on success. Fails loudly if the pinned commit cannot be
fetched so a drifted design baseline never silently degrades to "skipped".
"""
import argparse
import os
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
LOCK = Path(__file__).resolve().parent / "design.lock"


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--dest", type=Path, default=ROOT / "tmp" / "design-checkout")
    ap.add_argument("--depth", type=int, default=50, help="initial fetch depth; falls back to full fetch")
    args = ap.parse_args(argv)
    lock = tomllib.loads(LOCK.read_text(encoding="utf-8"))
    repo, commit = lock["repository"], lock["commit"]
    dest = args.dest
    dest.parent.mkdir(parents=True, exist_ok=True)
    def git(*a, **kw):
        return subprocess.run(["git", *a], capture_output=True, text=True, **kw)
    if not (dest / ".git").is_dir():
        if dest.exists():
            import shutil; shutil.rmtree(dest)
        r = git("init", "-q", str(dest))
        if r.returncode: print(r.stderr, file=sys.stderr); return 2
        git("-C", str(dest), "remote", "add", "origin", repo)
    have = git("-C", str(dest), "cat-file", "-e", f"{commit}^{{commit}}").returncode == 0
    if not have:
        r = git("-C", str(dest), "fetch", "-q", "--depth", str(args.depth), "origin", commit)
        if r.returncode:
            r = git("-C", str(dest), "fetch", "-q", "origin")
            if r.returncode: print(r.stderr, file=sys.stderr); return 2
    r = git("-C", str(dest), "checkout", "-q", "--detach", commit)
    if r.returncode: print(r.stderr, file=sys.stderr); return 2
    print(dest)
    return 0


if __name__ == "__main__":
    sys.exit(main())
