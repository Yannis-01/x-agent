#!/usr/bin/env python3
"""Export both OpenAPI versions to contracts/openapi/."""
import os
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
OUTPUT = ROOT / "contracts" / "openapi"
VERSIONS = ("v1", "v2")


def export_document(version):
    # All snapshots, including internal types for both SDK editions, use one Cargo profile.
    env = os.environ.copy()
    if env.get("CI_EVENT") == "merge_request":
        env["CARGO_PROFILE_DEV_DEBUG"] = "0"
    return subprocess.check_output(
        ["cargo", "run", "--quiet", "--locked", "-p", "codeagent-core",
         "--bin", "export-openapi", "--no-default-features", "--features", "openapi-export", "--", version],
        cwd=ROOT, env=env,
    )


def main():
    OUTPUT.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=OUTPUT) as directory:
        staged = Path(directory)
        for version in VERSIONS:
            (staged / f"openapi-{version}.json").write_bytes(export_document(version))

        for version in VERSIONS:
            name = f"openapi-{version}.json"
            destination = OUTPUT / name
            (staged / name).replace(destination)
            print(destination.relative_to(ROOT))


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        raise SystemExit(error.returncode) from None
