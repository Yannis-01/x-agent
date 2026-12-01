"""Build and run a trusted development host with its actual Rust shared libraries.

No plugin author interface is defined here. The normal Plugin crate is compiled
by cordis-loader. This command only prepares the host's native loading runtime.
"""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package", default="codeagent-core")
    target = parser.add_mutually_exclusive_group()
    target.add_argument("--bin", default=None)
    target.add_argument("--example")
    target.add_argument("--test")
    parser.add_argument("--target-dir", type=Path)
    parser.add_argument("--build-only", action="store_true")
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--receipt", type=Path)
    parser.add_argument("args", nargs=argparse.REMAINDER)
    options = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    kind = "example" if options.example else "test" if options.test else "bin"
    name = options.example or options.test or options.bin or "codeagent-core"
    command = ["cargo", "rustc", "--locked", "--manifest-path", str(root / "Cargo.toml"),
               "-p", options.package, f"--{kind}", name, "--message-format=json-render-diagnostics"]
    if options.target_dir:
        command += ["--target-dir", str(options.target_dir.resolve())]
    if options.offline:
        command.append("--offline")
    command += ["--", "-C", "prefer-dynamic"]
    artifacts = []
    executable = None
    with subprocess.Popen(command, cwd=root, stdout=subprocess.PIPE, text=True, encoding="utf-8") as process:
        for line in process.stdout:
            try:
                message = json.loads(line)
            except ValueError:
                print(line, end="", file=sys.stderr)
                continue
            if message.get("reason") == "compiler-message":
                print(message["message"].get("rendered", ""), end="", file=sys.stderr)
            if message.get("reason") == "compiler-artifact":
                artifacts += message.get("filenames", [])
                if message["target"]["name"] == name and message.get("executable"):
                    executable = Path(message["executable"])
        if process.wait():
            return process.returncode
    if executable is None:
        raise RuntimeError("Cargo did not report the development host executable")
    environment = os.environ.copy()
    sysroot = subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip()
    compiler = subprocess.check_output(["rustc", "-vV"], text=True)
    host = next(line.removeprefix("host: ") for line in compiler.splitlines() if line.startswith("host: "))
    directories = {str(Path(file).parent) for file in artifacts if Path(file).suffix in {".dll", ".so", ".dylib"}}
    directories.add(str(Path(sysroot) / "lib" / "rustlib" / host / "lib"))
    # Core's DLL is also copied to the profile root by Cargo.
    directories.add(str(executable.parent.parent if kind in {"example", "test"} else executable.parent))
    if options.target_dir:
        directories.add(str(options.target_dir.resolve() / "debug"))
    for variable in ("PATH", "LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH"):
        inherited = [part for part in environment.get(variable, "").split(os.pathsep) if part]
        environment[variable] = os.pathsep.join(sorted(directories) + inherited)
    if options.receipt:
        import hashlib
        options.receipt.parent.mkdir(parents=True, exist_ok=True)
        options.receipt.write_text(json.dumps({"executable": str(executable),
            "sha256": hashlib.file_digest(executable.open("rb"), "sha256").hexdigest(),
            "compiler": compiler, "libraries": sorted(directories)}, indent=2) + "\n", encoding="utf-8")
    if options.build_only:
        print(executable)
        return 0
    arguments = options.args[1:] if options.args[:1] == ["--"] else options.args
    return subprocess.call([str(executable), *arguments], env=environment, cwd=root)


if __name__ == "__main__":
    sys.exit(main())
