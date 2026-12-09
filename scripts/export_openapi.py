#!/usr/bin/env python3
"""Export both OpenAPI versions to contracts/openapi/."""
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
OUTPUT = ROOT / "contracts" / "openapi"
VERSIONS = ("v1", "v2")


def main():
    OUTPUT.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=OUTPUT) as directory:
        staged = Path(directory)
        for version in VERSIONS:
            with (staged / f"openapi-{version}.json").open("wb") as output:
                subprocess.run(
                    ["cargo", "run", "--quiet", "--locked", "-p", "codeagent-core",
                     "--bin", "export-openapi", "--features", "openapi-export", "--", version],
                    cwd=ROOT,
                    stdout=output,
                    check=True,
                )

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
