#!/usr/bin/env python3
"""Build and verify both Rust SDK crates using the exported public snapshots."""
import argparse
import json
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile

from cargo_task import cargo_environment, exit_on_termination, run_task

ROOT = Path(__file__).resolve().parents[1]
SDK = ROOT / "clients/agent-client-sdk/rust"


def package(output):
    workspace = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--locked", "--format-version", "1"], cwd=ROOT))
    build_dir = Path(workspace.get("build_directory") or workspace["target_directory"])
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output) as temporary:
        stage = Path(temporary).resolve()
        target = stage / "cargo"
        environment = cargo_environment(target, build_dir=build_dir)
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
            run_task([sys.executable, "-B", str(ROOT / "scripts/generate_rust_sdk.py"),
                      "--edition", edition, "--from-source",
                      "--output", str(source / "src/gen")], check=True)
            run_task(["cargo", "package", "--allow-dirty", "--target-dir", str(target)],
                     cwd=source, env=environment, check=True)
            metadata = subprocess.check_output(
                ["cargo", "metadata", "--no-deps", "--format-version", "1"], cwd=source, env=environment)
            version = json.loads(metadata)["packages"][0]["version"]
            archive = target / "package" / f"{name}-{version}.crate"
            crates.append(archive.replace(stage / archive.name))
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
    signal.signal(signal.SIGTERM, exit_on_termination)
    sys.exit(main())
