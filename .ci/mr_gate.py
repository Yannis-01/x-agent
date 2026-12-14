"""Select packages from the staged Jenkins pre-merge and run the MR gate."""
from collections import defaultdict
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tomllib


def affected_packages(root, paths, metadata):
    members = set(metadata["workspace_members"])
    packages = {p["id"]: p for p in metadata["packages"] if p["id"] in members}
    if not members or set(packages) != members:
        raise ValueError("incomplete workspace metadata")
    # A nested member owns its source independently of the enclosing package.
    roots = {Path(p["manifest_path"]).parent.relative_to(root): ident for ident, p in packages.items()}
    changed = set()
    for path in paths:
        owner = next((roots[d] for d in path.parents if d in roots), None)
        if owner is None:
            return [], "changed path outside workspace packages"
        changed.add(owner)

    dependents = defaultdict(set)
    for ident, package in packages.items():
        # The path identifies a dependency even when Cargo.toml renames it.
        # Include optional, target-specific, build and dev dependencies.
        for dep in package["dependencies"]:
            if dep.get("path"):
                dep_dir = Path(dep["path"]).relative_to(root)
                if dep_dir not in roots:
                    return [], "path dependency outside the workspace graph"
                dependents[roots[dep_dir]].add(ident)
    pending = list(changed)
    while pending:
        for dependent in dependents[pending.pop()] - changed:
            changed.add(dependent)
            pending.append(dependent)
    return sorted(packages[i]["name"] for i in changed & members), "changed packages and their dependents"


def has_source_overrides(root):
    # An overridden registry/git package can lead back into a workspace member
    # through edges that Cargo deliberately omits from --no-deps metadata.
    locations = [root / "Cargo.toml", root / ".cargo/config.toml", root / ".cargo/config"]
    for location in locations:
        if location.is_file():
            with location.open("rb") as file:
                config = tomllib.load(file)
            if "patch" in config or "replace" in config or "paths" in config or "include" in config:
                return True
    return False


def select_packages(root):
    try:
        # In Jenkins HEAD is the exact target commit. The PR was merged into the
        # index without committing. Treat renames as a deletion plus an addition.
        diff = subprocess.check_output(
            ["git", "diff", "--cached", "--no-renames", "--name-only", "-z", "HEAD", "--"], cwd=root
        )
        paths = [Path(os.fsdecode(name)) for name in diff.split(b"\0") if name]
        if not paths:
            return [], "no staged paths"
        for path in paths:
            if (len(path.parts) == 1 or path.parts[0] in {".ci", ".cargo", "contracts"}
                    or path.name == "Cargo.lock" or (path.name == "Cargo.toml" and not (root / path).is_file())):
                return [], "workspace input or removed package manifest"
            if path.name == "Cargo.toml":
                old = subprocess.run(["git", "show", "HEAD:" + path.as_posix()], cwd=root,
                                     stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
                if old.returncode:
                    return [], "package added or moved; compare both workspaces"
                with (root / path).open("rb") as file:
                    name = tomllib.load(file).get("package", {}).get("name")
                if name != tomllib.loads(old.stdout.decode("utf-8")).get("package", {}).get("name"):
                    return [], "package renamed; compare both workspaces"
        if has_source_overrides(root):
            return [], "workspace dependency overrides"
        metadata = subprocess.check_output([
            "cargo", "metadata", "--format-version", "1", "--locked", "--offline", "--no-deps",
        ], cwd=root)
        return affected_packages(root, paths, json.loads(metadata))
    except (OSError, subprocess.CalledProcessError, ValueError, KeyError, TypeError) as exc:
        print(f"Cannot determine affected Cargo packages: {exc}", file=sys.stderr)
        return [], "could not determine affected packages"


def gate_command(arguments, packages):
    # BotGate parses fmt diagnostics from bounded output. Absolute checkout
    # paths differ in length, so the 256 KiB default can cut off different hunks.
    args = ["bot-gate", *arguments, "--step-output-limit", str(16 * 1024 * 1024),
            "--stream-logs", "never", "--skip", "metric"]
    for package in packages:
        args.extend(["--package", package])
    return args


def gate_environment():
    # BotGate 1.4.2 launches its Cargo steps through PATH. Both checkouts use
    # the adapter shipped with this build, including when master predates it.
    wrapper = Path(__file__).resolve().parent / "mr-cargo-bin"
    path = os.pathsep.join(entry for entry in os.get_exec_path() if Path(entry).resolve() != wrapper)
    cargo = shutil.which("cargo", path=path)
    if not cargo:
        raise FileNotFoundError("cargo is required to run the MR gate")
    # Keep the cargo filename. Resolving a rustup proxy symlink changes its dispatch.
    return {**os.environ, "MR_GATE_REAL_CARGO": os.path.abspath(cargo), "PATH": str(wrapper) + os.pathsep + path}


def main():
    out_dir = Path(sys.argv[1])
    packages, reason = select_packages(Path.cwd())
    mode = "packages" if packages else "workspace"
    print(f"[BotGate] {reason}: {', '.join(packages) or 'full workspace'}", flush=True)
    out_dir.mkdir(parents=True, exist_ok=True)
    (out_dir / "gate-scope.json").write_text(json.dumps({
        "mode": mode, "packages": packages, "reason": reason,
    }), encoding="utf-8")
    args = gate_command(sys.argv[2:], packages)
    os.execvpe(args[0], args, gate_environment())


if __name__ == "__main__":
    main()
