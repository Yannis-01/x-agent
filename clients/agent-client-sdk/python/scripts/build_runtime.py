"""Build a private-index runtime wheel from a Core release directory (Python 3.11+, wheel)."""

import argparse
from pathlib import Path
import tomllib

from wheel.wheelfile import WheelFile

TAGS = {
    "linux-x64": "linux_x86_64",
    "linux-arm64": "linux_aarch64",
    "win32-x64": "win_amd64",
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform", choices=TAGS)
    parser.add_argument("release", type=Path)
    parser.add_argument("--cert", type=Path)
    parser.add_argument("--out-dir", type=Path, required=True)
    args = parser.parse_args()
    version = tomllib.loads(
        (Path(__file__).resolve().parents[1] / "pyproject.toml").read_text()
    )["project"]["version"]
    suffix = ".exe" if args.platform == "win32-x64" else ""
    binary = args.release / ("codeagent" + suffix)
    if (
        not binary.is_file()
        or not binary.stat().st_size
        or (args.cert and not args.cert.is_file())
    ):
        parser.error(
            "supply the Core release executable and a readable certificate if specified"
        )
    if not suffix and not binary.stat().st_mode & 0o111:
        parser.error("the Linux release executable must have execute permission")
    name = "codeagent3-runtime-" + args.platform
    stem = f"{name.replace('-', '_')}-{version}"
    tag = "py3-none-" + TAGS[args.platform]
    args.out_dir.mkdir(parents=True, exist_ok=True)
    dest = args.out_dir / f"{stem}-{tag}.whl"
    with WheelFile(str(dest), "w") as archive:
        archive.write(str(binary), "codeagent_sdk/bin/codeagentcli" + suffix)
        if args.cert:
            archive.write(str(args.cert), "codeagent_sdk/custom/cert.pem")
        archive.writestr(
            f"{stem}.dist-info/METADATA",
            f"Metadata-Version: 2.1\nName: {name}\nVersion: {version}\n",
        )
        archive.writestr(
            f"{stem}.dist-info/WHEEL",
            f"Wheel-Version: 1.0\nGenerator: codeagent3\nRoot-Is-Purelib: true\nTag: {tag}\n",
        )
    print(dest)


if __name__ == "__main__":
    main()
