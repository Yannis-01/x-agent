"""Check the production dependency direction and Cordis adapter ownership."""
from pathlib import Path
import re
import tomllib

ROOT = Path(__file__).resolve().parents[1]
PLUGIN_IMPL = re.compile(r"\bimpl\b[^;{}]*\bPlugin\s+for\b", re.DOTALL)
PLUGIN_DOMAINS = {
    "context-management",
    "model-management",
    "tools-and-extensions",
    "execution-and-scheduling",
    "interfaces-and-services",
    "agent-permissions-and-security",
    "infrastructure",
    "observability",
}
WIRE_DEPENDENCIES = {"serde", "serde_json"}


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
        if layer == "plugins":
            ownership = manifest.get("package", {}).get("metadata", {}).get("codeagent", {})
            if len(location.parts) != 3 or location.parts[1] not in PLUGIN_DOMAINS:
                problems.append(f"{location}: plugins belong in plugins/<business-domain>/<crate>")
            elif ownership.get("domain") != location.parts[1]:
                problems.append(f"{location}: package.metadata.codeagent.domain must match its business directory")
            if not ownership.get("logical_plugins"):
                problems.append(f"{location}: declare the logical plugin responsibilities in package metadata")
        for table in dependency_tables(manifest):
            for name, dependency in table.items():
                base = member
                if isinstance(dependency, dict) and dependency.get("workspace"):
                    dependency = inherited[name]
                    base = root
                if location == Path("commons/contracts/wire") and (
                    name not in WIRE_DEPENDENCIES
                    or (isinstance(dependency, dict) and (dependency.get("path") or dependency.get("git")))
                ):
                    problems.append(f"{location}: wire DTOs only depend on serde and serde_json")
                if not isinstance(dependency, dict):
                    continue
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
                if layer == "kernel" and destination.parts[0] != "kernel":
                    problems.append(f"{location}: the Cordis framework must not depend on CodeAgent layers")
                if layer == "clients" and (
                    destination.parts[0] in {"plugins", "app", "kernel"}
                    or destination in {Path("commons/contracts/services"), Path("commons/contracts/worker-host"), Path("commons/contracts/edge")}
                ):
                    problems.append(f"{location}: clients must use public contracts instead of runtime implementations or Service slots")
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
                problems.append(f"{source.relative_to(root)}: Cordis lifecycle belongs in plugins/<business-domain>/<crate>/src/plugin.rs or src/plugin/")
    return sorted(set(problems))


if __name__ == "__main__":
    violations = check_boundaries(ROOT)
    for violation in violations:
        print(violation)
    if violations:
        raise SystemExit(1)
    print("Plugin dependency boundaries are valid.")
