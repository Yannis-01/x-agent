"""Enforce the AgentDesign layer matrix and engineering targets on locked facts.

Authority: AgentDesign arch_spec/4+1视图/CodeAgent-code-view.md §3/§7/§13/§14
and arch_spec/最小AgentCore目标架构基线.md §5. Thresholds come from the design,
never from current code statistics. Known gaps are registered one-by-one in
scripts/architecture_exceptions.json with a design reference; a registered gap
that disappears must be removed from the registry (stale entries fail too).

Exit codes: 0 = compliant (registered gaps reported), 1 = new/stale violation,
2 = metadata/source error.
"""

import argparse
from collections import defaultdict
import importlib.util
import json
from pathlib import Path
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[1]
EXCEPTIONS_PATH = Path(__file__).resolve().parent / "architecture_exceptions.json"

_spec = importlib.util.spec_from_file_location(
    "plugin_boundaries", Path(__file__).resolve().parent / "check_plugin_boundaries.py")
PB = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(PB)

# 开发视图 §7 layer matrix: source layer -> allowed production target layers.
LAYER_MATRIX = {
    "app": {"runtime"},
    "runtime": {"runtime", "plugin", "contract", "common", "adapter", "external-contract", "cordis"},
    "plugin": {"contract", "common", "external-contract", "cordis"},
    "contract": {"contract", "common", "external-contract", "cordis"},
    "wire": {"common", "external-contract"},
    # 开发视图 §7 依赖图明示「Core 插件 ──> cordis-plugin-sdk、common」且
    # cordis-plugin-sdk 位于 crates/common，故 common 允许依赖 Cordis 框架。
    "common": {"common", "contract", "external-contract", "cordis"},
    "adapter": {"external-contract", "contract", "common"},
    "client": set(),
    "tutorial": {"plugin", "external-contract", "contract", "cordis"},
    # external-wire 是边界协议的 Core 侧生成物，依赖契约仓的 boundary-wire/core-proto。
    "external-contract": {"contract"},
}

# 开发视图 §3.2: the composition root includes the bootstrap-* support crates
# split out of bootstrap-runtime; they are runtime, not unknown packages.
BOOTSTRAP_SUPPORT_PREFIX = "crates/core/bootstrap-"

# 开发视图 §13/§14.1: bootstrap production sources <= 10_000 lines, process
# state structs <= 10 fields. 最小基线 §5: kernel 10_000..15_000 lines.
BOOTSTRAP_LINE_TARGET = 10_000
STATE_FIELD_TARGET = 10
KERNEL_LINE_MIN = 10_000
KERNEL_LINE_MAX = 15_000


def layer_of(location):
    posix = location.as_posix()
    if posix.startswith(BOOTSTRAP_SUPPORT_PREFIX):
        return "runtime"
    if posix.startswith("CodeAgent-Cordis/"):
        return "cordis"
    return PB.layer_of(location)


def production_edges(root):
    """(source, target, dep-name) for every production path/git dependency.

    `root` and every Cargo-reported member path are resolved to their real path
    first: on macOS a checkout under /var is reported by cargo as /private/var,
    and an unresolved root would make `relative_to` / `is_relative_to` skip every
    in-repo dependency.
    """
    root = root.resolve()
    inherited = tomllib.loads(
        (root / "Cargo.toml").read_text(encoding="utf-8-sig")
    )["workspace"].get("dependencies", {})
    edges = []
    for member, _targets in PB.workspace_members(root):
        location = member.resolve().relative_to(root)
        manifest = tomllib.loads((member / "Cargo.toml").read_text(encoding="utf-8-sig"))
        for table, production in PB.dependency_tables(manifest):
            if not production:
                continue
            for name, dependency in table.items():
                base = member
                if isinstance(dependency, dict) and dependency.get("workspace"):
                    dependency, base = inherited.get(name, {}), root
                if not isinstance(dependency, dict):
                    continue
                if "path" in dependency:
                    target = (base / dependency["path"]).resolve()
                    if not target.is_relative_to(root):
                        continue
                    edges.append((location, target.relative_to(root), name))
                elif "git" in dependency:
                    repository = dependency["git"].rstrip("/")
                    package = dependency.get("package", name)
                    if repository == PB.CORDIS_REPOSITORY and package in PB.CORDIS_PACKAGES:
                        edges.append((location, Path("CodeAgent-Cordis") / package, name))
                    elif repository == PB.CONTRACTS_REPOSITORY:
                        edges.append((location, Path("CodeAgentContracts") / package, name))
    return edges


def find_cycles(edges):
    graph = defaultdict(set)
    for source, target, _ in edges:
        graph[source.as_posix()].add(target.as_posix())
    color, cycles = defaultdict(int), []

    def visit(node, stack):
        color[node] = 1
        stack.append(node)
        for nxt in sorted(graph[node]):
            if color[nxt] == 1:
                cycles.append(stack[stack.index(nxt):] + [nxt])
            elif color[nxt] == 0:
                visit(nxt, stack)
        stack.pop()
        color[node] = 2

    sys.setrecursionlimit(10000)
    for node in sorted(graph):
        if color[node] == 0:
            visit(node, [])
    return cycles


def production_line_count(root, crate):
    member = root / crate
    manifest = tomllib.loads((member / "Cargo.toml").read_text(encoding="utf-8-sig"))
    targets = []
    for kind, key in (("lib", "lib"), ("bin", "bin")):
        section = manifest.get(key)
        if isinstance(section, dict) and "path" in section:
            targets.append({"kind": [kind], "src_path": str(member / section["path"])})
    sources = PB.production_sources(member, targets)
    return sum(len(p.read_text(encoding="utf-8-sig").splitlines()) for p in sources), len(sources)


def check(root, exceptions):
    findings = []

    def add(rule, key, message):
        findings.append({"rule": rule, "key": key, "message": message})

    edges = production_edges(root)
    for source, target, name in edges:
        source_layer, target_layer = layer_of(source), layer_of(target)
        if source_layer == "unknown":
            add("unknown-layer", f"unknown-layer:{source.as_posix()}",
                f"{source}: package has no reviewed layer classification")
            continue
        if target_layer == "unknown":
            add("unknown-layer", f"unknown-layer:{target.as_posix()}",
                f"{target}: dependency target has no reviewed layer classification")
            continue
        if target_layer not in LAYER_MATRIX[source_layer]:
            # 开发视图 §7：extension_management 可直接依赖其实现组件（内核扩展子系统
            # 是它的组成元素），plugin -> adapter 的这条边是设计许可。
            extension_management_impl = (
                source == Path("crates/core/plugins/tools-and-extensions/extension-management")
                and target_layer == "adapter"
                and target.is_relative_to(Path("crates/compatibility"))
            )
            if extension_management_impl:
                continue
            key = f"layer-edge:{source.as_posix()}->{target.as_posix()}"
            add("layer-edge", key,
                f"{source} ({source_layer}) -> {target} ({target_layer}) via {name}")

    for cycle in find_cycles(edges):
        add("dependency-cycle", "cycle:" + "->".join(cycle),
            "production dependency cycle: " + " -> ".join(cycle))

    bootstrap_crates = sorted(
        p.parent.relative_to(root).as_posix()
        for p in root.glob("crates/core/bootstrap*/Cargo.toml")
    )
    total_lines = 0
    for crate in bootstrap_crates:
        lines, _ = production_line_count(root, Path(crate))
        total_lines += lines
    if total_lines > BOOTSTRAP_LINE_TARGET:
        add("bootstrap-size", "bootstrap-size",
            f"bootstrap production sources {total_lines} lines across "
            f"{len(bootstrap_crates)} crates (design target <= {BOOTSTRAP_LINE_TARGET})")

    for struct_name, (relative, _baseline) in PB.BOOTSTRAP_STATE_FIELD_BASELINES.items():
        if not (root / relative).is_file():
            continue
        fields = PB.struct_field_count(root / relative, struct_name)
        if fields is not None and fields > STATE_FIELD_TARGET:
            add("state-fields", f"state-fields:{struct_name}",
                f"{relative}: {struct_name} has {fields} fields "
                f"(design target <= {STATE_FIELD_TARGET})")

    kernel_crate = Path("crates/common/agent-core-kernel")
    if (root / kernel_crate / "Cargo.toml").is_file():
        kernel_lines, _ = production_line_count(root, kernel_crate)
    else:
        kernel_lines = 0
    if kernel_lines > KERNEL_LINE_MAX:
        add("kernel-size", "kernel-size",
            f"agent-core-kernel production sources {kernel_lines} lines "
            f"(design target {KERNEL_LINE_MIN}..{KERNEL_LINE_MAX})")

    unique = {}
    for finding in findings:
        unique.setdefault(finding["key"], finding)
    findings = list(unique.values())
    # domain-purity 条目由 check_domain_purity.py 负责核对，本脚本只管自己的规则。
    registered = {entry["key"]: entry for entry in exceptions
                  if not entry["key"].startswith("domain-purity:")}
    active, stale_keys = [], set(registered)
    for finding in findings:
        entry = registered.get(finding["key"])
        if entry is None:
            active.append(finding)
        else:
            stale_keys.discard(finding["key"])
            finding["registered"] = entry.get("design_ref", "")
    for key in sorted(stale_keys):
        active.append({"rule": "stale-exception", "key": key,
                       "message": f"registered gap no longer exists; remove {key} from the registry"})
    return findings, active


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path, help="write a JSON findings report")
    args = parser.parse_args(argv)
    try:
        exceptions = json.loads(EXCEPTIONS_PATH.read_text(encoding="utf-8"))["exceptions"]
        findings, active = check(ROOT, exceptions)
    except (OSError, ValueError, KeyError, tomllib.TOMLDecodeError) as error:
        print(f"architecture-constraints error: {error}", file=sys.stderr)
        return 2
    registered_count = sum(1 for f in findings if "registered" in f)
    for finding in findings:
        if "registered" in finding:
            print(f"registered [{finding['rule']}] {finding['message']} ({finding['registered']})")
    for finding in active:
        print(f"NEW [{finding['rule']}] {finding['message']}")
    print(f"Architecture constraints: {registered_count} registered gaps, {len(active)} new findings")
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps(
            {"mode": "locked-metadata", "findings": findings, "new": active},
            ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return int(bool(active))


if __name__ == "__main__":
    sys.exit(main())
