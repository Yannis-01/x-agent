#!/usr/bin/env python3
"""Build and verify both Rust SDK crates using the exported public snapshots."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
SDK = ROOT / "clients/agent-client-sdk/rust"


def package(output):
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output) as temporary:
        stage = Path(temporary).resolve()
        crates = []
        for edition in ("public", "full"):
            name = "codeagent-sdk" if edition == "public" else "codeagent-sdk-full"
            source = stage / name
            shutil.copytree(SDK / "src", source / "src", ignore=shutil.ignore_patterns("gen"))
            shutil.copytree(SDK / "tests", source / "tests")
            shutil.copy2(SDK / "README.md", source)
            manifest = (SDK / "Cargo.toml").read_text()
            if edition == "full":
                manifest = manifest.replace('name = "codeagent-sdk"', f'name = "{name}"', 1)
                manifest += '\n[lib]\nname = "codeagent_sdk"\n'
            (source / "Cargo.toml").write_text(manifest + "\n[workspace]\n")
            shutil.copy2(ROOT / "Cargo.lock", source)
            subprocess.run([sys.executable, "-B", str(ROOT / "scripts/generate_rust_sdk.py"),
                            "--edition", edition, "--from-source",
                            "--output", str(source / "src/gen")], check=True)
            target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")).resolve()
            subprocess.run(["cargo", "package", "--allow-dirty", "--target-dir", str(target)],
                           cwd=source, check=True)
            metadata = subprocess.check_output(
                ["cargo", "metadata", "--no-deps", "--format-version", "1"], cwd=source)
            version = json.loads(metadata)["packages"][0]["version"]
            archive = target / "package" / f"{name}-{version}.crate"
            crates.append(Path(shutil.copy2(archive, stage)))
        return [archive.replace(output / archive.name) for archive in crates]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out-dir", type=Path, default=ROOT / "tmp/ci/rust-sdk")
    parser.add_argument("--github-output", type=Path, help="write exact archive paths for GitHub Actions")
    parser.add_argument("--save-dist", action="store_true", help="archive this build with Jenkins saveDist")
    args = parser.parse_args()
    archives = package(args.out_dir)
    if args.github_output:
        with args.github_output.open("a", encoding="utf-8") as out:
            for edition, archive in zip(("public", "full"), archives):
                print(f"{edition}={archive.resolve()}", file=out)
    if args.save_dist:
        return subprocess.run(["saveDist", *archives], check=False).returncode
    return 0


if __name__ == "__main__":
    sys.exit(main())
