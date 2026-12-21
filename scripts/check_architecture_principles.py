"""Enforce the reviewed AgentCore architecture contract on locked code facts.

The authoritative design is AgentDesign/arch_spec/最小AgentCore目标架构基线.md.
This checker intentionally has no snapshot-update or auto-approval mechanism.
Intentional boundary changes require updating the design and these reviewed rules.

Exit codes: 0 = compliant, 1 = architecture violation, 2 = metadata/source error.
"""

import argparse
import json
from pathlib import Path
import re
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[1]
SPEC = "agent-core-spec"
KERNEL = "agent-core-kernel"
KERNEL_MANIFEST = Path("crates/common/agent-core-kernel/Cargo.toml")
CONTRACTS_SOURCE = "git+ssh://git@gitcode.com/rit-cac/CodeAgentContracts.git#"

# A-CORE-01: the four required host ports.
REQUIRED_PORTS = frozenset({"ModelPort", "ToolPort", "RunStore", "EventSink"})
# A-CORE-02: policy remains a host ToolPort adapter capability.
FORBIDDEN_PORT_TRAITS = frozenset({"PolicyService"})
# These are collaborator/helper interfaces, not additional required host ports.
APPROVED_PORT_TRAITS = REQUIRED_PORTS | frozenset({
    "PreparedModelCall", "BeforeSendObserver", "ExecutionGrantMirrorWriter",
    "ContextAssembler",
})
# A-CORE-08: protocol-owned execution identities.
REQUIRED_IDENTITIES = frozenset({
    "ConversationId", "TurnId", "RunId", "CallId", "Revision",
})

# 开发视图 §4: direct dependencies are a reviewed allowlist, including dev/build
# dependencies. A new dependency requires architecture review in the same code PR.
ALLOWED_DEPENDENCIES = {
    SPEC: frozenset({"futures-util", "serde", "serde_json", "tokio"}),
    KERNEL: frozenset({
        "agent-core-spec", "chrono", "futures-util", "serde", "serde_json",
        "sha2", "tokio",
    }),
}
TOKIO_ALLOWED_FEATURES = frozenset({"sync"})

TRAIT_RE = re.compile(r"^\s*pub\s+trait\s+(\w+)", re.MULTILINE)
DECLARATION_RE = re.compile(r"^\s*pub\s+(?:struct|type|enum)\s+(\w+)", re.MULTILINE)
ID_MACRO_RE = re.compile(r"id_type!\s*\(\s*(\w+)\s*\)")
COMMIT_RE = re.compile(r"[0-9a-f]{40}")


def load_metadata(root, *, offline=False):
    """Resolve the exact lockfile-selected local and external packages."""
    command = ["cargo", "metadata", "--locked", "--format-version", "1"]
    if offline:
        command.append("--offline")
    try:
        result = subprocess.run(
            command, cwd=root, capture_output=True, text=True, encoding="utf-8",
        )
    except OSError as error:
        raise RuntimeError(f"cannot execute cargo metadata: {error}") from error
    if result.returncode:
        detail = result.stderr.strip() or result.stdout.strip()
        raise RuntimeError(f"cargo metadata --locked failed: {detail}")
    try:
        return json.loads(result.stdout)
    except json.JSONDecodeError as error:
        raise RuntimeError(f"cargo metadata returned invalid JSON: {error}") from error


def manifest_dependency_entries(manifest):
    """Yield production/build dependency declarations, including target-specific ones."""
    for table in [manifest, *manifest.get("target", {}).values()]:
        if not isinstance(table, dict):
            continue
        for section in ("dependencies", "build-dependencies", "build_dependencies"):
            for name, declaration in table.get(section, {}).items():
                yield section, name, declaration


def source_inventory(manifest_path):
    source_root = manifest_path.parent / "src"
    traits, declarations, port_traits = set(), set(), set()
    sources = sorted(source_root.rglob("*.rs"))
    if not sources:
        raise ValueError(f"no Rust sources found under {source_root}")
    for source in sources:
        text = source.read_text(encoding="utf-8")
        file_traits = set(TRAIT_RE.findall(text))
        traits.update(file_traits)
        if source.relative_to(source_root).as_posix() == "agent_kernel/runtime/ports.rs":
            port_traits.update(file_traits)
        declarations.update(DECLARATION_RE.findall(text))
        declarations.update(ID_MACRO_RE.findall(text))
    return traits, declarations, port_traits


def check_architecture(packages, root):
    """Return structured findings for packages selected by Cargo metadata."""
    issues = []

    def add(rule, principle, message):
        issues.append({"rule": rule, "principle": principle, "message": message})

    selected = {SPEC: [], KERNEL: []}
    for package in packages:
        if package.get("name") in selected:
            selected[package["name"]].append(package)
    for name, matches in selected.items():
        if len(matches) != 1:
            add("package-resolution", "M0",
                f"expected exactly one locked {name} package, found {len(matches)}")
    if any(len(matches) != 1 for matches in selected.values()):
        return issues

    spec = selected[SPEC][0]
    kernel = selected[KERNEL][0]
    spec_manifest_path = Path(spec["manifest_path"]).resolve()
    kernel_manifest_path = Path(kernel["manifest_path"]).resolve()
    expected_kernel = (root / KERNEL_MANIFEST).resolve()

    if kernel.get("source") is not None or kernel_manifest_path != expected_kernel:
        add("crate-ownership", "开发视图§4",
            f"{KERNEL} must be the local workspace crate at {expected_kernel}")
    spec_source = spec.get("source") or ""
    locked_commit = spec_source.rsplit("#", 1)[-1]
    if not spec_source.startswith(CONTRACTS_SOURCE) or not COMMIT_RE.fullmatch(locked_commit):
        add("crate-ownership", "开发视图§4",
            f"{SPEC} must resolve to an immutable CodeAgentContracts commit, got {spec_source!r}")

    for package_name, package in ((SPEC, spec), (KERNEL, kernel)):
        allowed = ALLOWED_DEPENDENCIES[package_name]
        for dependency in package.get("dependencies", []):
            dependency_name = dependency["name"]
            if dependency_name not in allowed:
                kind = dependency.get("kind") or "normal"
                add("unapproved-dependency", "开发视图§4",
                    f"{package_name} has unreviewed {kind} dependency {dependency_name}")

    kernel_dependencies = {
        dependency["name"] for dependency in kernel.get("dependencies", [])
        if dependency.get("kind") is None
    }
    if SPEC not in kernel_dependencies:
        add("dependency-direction", "开发视图§4", f"{KERNEL} must depend on {SPEC}")
    if any(dependency["name"] == KERNEL for dependency in spec.get("dependencies", [])):
        add("dependency-direction", "开发视图§4", f"{SPEC} must not depend on {KERNEL}")

    # Tokio 纯净性按 Cargo 元数据已解析的直接依赖判定：真实包名、种类、默认功能、
    # features 都取自元数据，成员清单别名或 workspace 继承别名都无法绕过。
    for package_name, package in ((SPEC, spec), (KERNEL, kernel)):
        for dependency in package.get("dependencies", []):
            if dependency.get("name") != "tokio":
                continue
            if dependency.get("kind") not in (None, "normal"):
                continue
            features = set(dependency.get("features", []))
            uses_defaults = dependency.get("uses_default_features", True)
            if uses_defaults or not features <= TOKIO_ALLOWED_FEATURES:
                add("runtime-purity", "开发视图§4",
                    f"{package_name} tokio must disable defaults and use only sync "
                    f"(defaults={uses_defaults}, features={sorted(features)})")

    try:
        traits, declarations, port_traits = source_inventory(spec_manifest_path)
    except (OSError, ValueError) as error:
        add("source-unreadable", "M0", str(error))
        return issues
    for port in sorted(REQUIRED_PORTS - port_traits):
        add("port-missing", "A-CORE-01",
            f"required port {port} is absent from agent_kernel/runtime/ports.rs")
    for trait in sorted(traits & FORBIDDEN_PORT_TRAITS):
        add("fifth-port", "A-CORE-02",
            f"{trait} must remain a host adapter capability, not a protocol trait")
    unapproved = ((port_traits - APPROVED_PORT_TRAITS)
                  | ({trait for trait in traits if trait.endswith("Port")} - REQUIRED_PORTS))
    for trait in sorted(unapproved - FORBIDDEN_PORT_TRAITS):
        add("unapproved-port", "A-CORE-01/02",
            f"port-like trait {trait} is not in the reviewed architecture contract")
    for identity in sorted(REQUIRED_IDENTITIES - declarations):
        add("id-missing", "A-CORE-08", f"protocol identity {identity} is missing")
    return issues


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--offline", action="store_true", help="use only the local Cargo cache")
    parser.add_argument("--report", type=Path, help="write a JSON findings report")
    args = parser.parse_args(argv)
    try:
        metadata = load_metadata(ROOT, offline=args.offline)
    except RuntimeError as error:
        print(f"metadata-error: {error}", file=sys.stderr)
        return 2
    issues = check_architecture(metadata.get("packages", []), ROOT)
    spec = next((p for p in metadata.get("packages", []) if p.get("name") == SPEC), {})
    spec_source = spec.get("source", "unresolved")
    print(f"Architecture gate: locked {SPEC} source {spec_source}")
    for issue in issues:
        rule, principle, message = issue["rule"], issue["principle"], issue["message"]
        print(f"{rule} [{principle}]: {message}")
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        report = {
            "mode": "locked-metadata",
            "spec_source": spec.get("source"),
            "findings": issues,
        }
        args.report.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n",
                               encoding="utf-8")
    print(f"Architecture gate: {len(issues)} findings")
    return int(bool(issues))


if __name__ == "__main__":
    sys.exit(main())
