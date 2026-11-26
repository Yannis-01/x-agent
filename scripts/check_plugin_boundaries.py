"""Check the production dependency direction and Cordis adapter ownership."""
from pathlib import Path
import re
import tomllib

ROOT = Path(__file__).resolve().parents[1]
PLUGIN_IMPL = re.compile(r"\bimpl\b[^;{}]*\bPlugin\s+for\b", re.DOTALL)


def dependency_tables(manifest):
    yield manifest.get("dependencies", {})
    yield manifest.get("build-dependencies", {})
    for target in manifest.get("target", {}).values():
        yield target.get("dependencies", {})
        yield target.get("build-dependencies", {})


def check_boundaries(root):
    root = root.resolve()
    workspace = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8-sig"))["workspace"]
    inherited = workspace.get("dependencies", {})
    problems = []
    members = sorted({path for pattern in workspace["members"] for path in root.glob(pattern)})
    for member in members:
        location = member.relative_to(root)
        manifest = tomllib.loads((member / "Cargo.toml").read_text(encoding="utf-8-sig"))
        layer = location.parts[0]
        for table in dependency_tables(manifest):
            for name, dependency in table.items():
                if not isinstance(dependency, dict):
                    continue
                base = member
                if dependency.get("workspace"):
                    dependency = inherited[name]
                    base = root
                if not isinstance(dependency, dict) or "path" not in dependency:
                    continue
                target = (base / dependency["path"]).resolve()
                if not target.is_relative_to(root):
                    problems.append(f"{location}: local production dependency {name} leaves the workspace")
                    continue
                destination = target.relative_to(root)
                if layer == "plugins" and destination.parts[0] in {"plugins", "app", "clients"}:
                    problems.append(f"{location}: production dependency {name} must use commons/contracts instead of {destination}")
                if layer == "commons" and destination.parts[0] not in {"commons", "kernel"}:
                    problems.append(f"{location}: shared code must not depend on {destination}")
                if destination.parts[0] == "kernel" and destination != Path("kernel/cordis-kernel"):
                    problems.append(f"{location}: kernel/ only contains the Cordis framework")

        if layer == "plugins" and not (member / "src/plugin.rs").is_file():
            problems.append(f"{location}: Cordis adapters require src/plugin.rs")
        # Framework examples/tutorials implement Plugin to demonstrate the framework.
        if layer in {"kernel", "examples", "codeagent-plugin-tutorial"}:
            continue
        for source in (member / "src").rglob("*.rs"):
            if not PLUGIN_IMPL.search(source.read_text(encoding="utf-8-sig")):
                continue
            relative = source.relative_to(member / "src")
            if layer != "plugins" or (relative != Path("plugin.rs") and relative.parts[0] != "plugin"):
                problems.append(f"{source.relative_to(root)}: Cordis lifecycle belongs in plugins/<crate>/src/plugin.rs or src/plugin/")
    return sorted(set(problems))


if __name__ == "__main__":
    violations = check_boundaries(ROOT)
    for violation in violations:
        print(violation)
    if violations:
        raise SystemExit(1)
    print("Plugin dependency boundaries are valid.")
