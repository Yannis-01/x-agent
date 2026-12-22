"""Enforce AgentDesign §13/§14.4 domain-purity rules on the generic plugins.

Authority: AgentDesign arch_spec/4+1视图/CodeAgent-code-view.md §13/§14.4 and
arch_spec/最小AgentCore目标架构基线.md A-CORE-10/12. The design targets are
fixed; current violations are registered per-item in the shared registry
scripts/architecture_exceptions.json (rule prefix domain-purity).

Exit codes: 0 = compliant (registered gaps reported), 1 = new/stale violation,
2 = source error.
"""

import argparse
import json
from pathlib import Path
import re
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[1]
EXCEPTIONS_PATH = Path(__file__).resolve().parent / "architecture_exceptions.json"

SESSION = Path("crates/core/plugins/context-management/session-management")
PERMISSION = Path("crates/core/plugins/agent-permissions-and-security/permission")
APPROVAL = Path("crates/core/plugins/agent-permissions-and-security/permission-approval")

# §13: session_management 的 Cargo 依赖不含 rusqlite、sqlx 与 axum。
SESSION_BANNED_DEPS = ("rusqlite", "sqlx", "sqlx-core", "sqlx-sqlite", "sqlx-postgres", "axum")
# §13: permission 不含 tree-sitter。
PERMISSION_BANNED_DEPS = ("tree-sitter", "tree-sitter-bash", "tree-sitter-powershell")

# §14.4: 品牌提示词、客户端标题占位符、审批中文文案与 DefaultHasher 摘要。
CONTENT_RULES = (
    (SESSION, re.compile(r"CodeAgent\s*[—-]\s*an interactive"), "brand-prompt",
     "brand system prompt hardcoded in session management"),
    (SESSION, re.compile(r'"TUI session:"|"opentui:"'), "client-placeholder",
     "client title placeholder hardcoded in session management"),
    (SESSION / "src/codeagent/transcript_jsonl", re.compile(r"working_directory"), "cwd-layout",
     "transcript layout assumes a local working directory"),
    (APPROVAL, re.compile(r"DefaultHasher"), "weak-digest",
     "approval binding digest uses non-cryptographic DefaultHasher"),
    (APPROVAL, re.compile(r'"Bash"\s*\|\s*"PowerShell"'), "tool-name-rules",
     "approval rules hardcode Bash/PowerShell tool names"),
)


def production_dependency_names(manifest):
    """Resolve dependency *package* names, not the manifest key.

    Cargo lets a dependency be renamed: `db = { package = "sqlx", version = "0.8" }`
    depends on sqlx while the key says `db`. Banned-dependency checks must look at
    the resolved package name, otherwise a rename bypasses the rule.
    """
    names = set()
    for table in [manifest, *manifest.get("target", {}).values()]:
        if isinstance(table, dict):
            for section in ("dependencies", "build-dependencies", "build_dependencies"):
                for key, spec in table.get(section, {}).items():
                    names.add(spec.get("package", key) if isinstance(spec, dict) else key)
    return names


def check(root):
    findings = []

    def add(rule, key, message):
        findings.append({"rule": f"domain-purity:{rule}", "key": f"domain-purity:{key}",
                         "message": message})

    for crate, banned, label in ((SESSION, SESSION_BANNED_DEPS, "session"),
                                 (PERMISSION, PERMISSION_BANNED_DEPS, "permission")):
        manifest = tomllib.loads((root / crate / "Cargo.toml").read_text(encoding="utf-8-sig"))
        for name in sorted(production_dependency_names(manifest) & set(banned)):
            add("banned-dependency", f"{label}:{name}",
                f"{crate}: production dependency {name} must move to its owning plugin (§13)")

    for base, pattern, rule, message in CONTENT_RULES:
        directory = root / base
        # 只审生产源码：测试断言这些字符串的存在不构成违规。
        src_root = directory / "src" if (directory / "src").is_dir() else directory
        sources = sorted(src_root.rglob("*.rs")) if src_root.is_dir() else []
        for p in sources:
            text = p.read_text(encoding="utf-8-sig")
            count = len(pattern.findall(text))
            if count:
                rel = p.relative_to(root).as_posix()
                # 按规则+相对路径登记，限制每个文件的已核准命中数。
                add(rule, f"{rule}:{rel}",
                    f"{message}: {rel} ({count} hits)")
                findings[-1]["hits"] = count
                findings[-1]["file"] = rel
    return findings


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path, help="write a JSON findings report")
    args = parser.parse_args(argv)
    try:
        exceptions = json.loads(EXCEPTIONS_PATH.read_text(encoding="utf-8"))["exceptions"]
        findings = check(ROOT)
    except (OSError, ValueError, tomllib.TOMLDecodeError) as error:
        print(f"domain-purity error: {error}", file=sys.stderr)
        return 2
    registered = {entry["key"]: entry for entry in exceptions
                  if entry["key"].startswith("domain-purity:")}
    active, stale = [], set(registered)
    for finding in findings:
        entry = registered.get(finding["key"])
        if entry is None:
            active.append(finding)
            continue
        stale.discard(finding["key"])
        # 内容规则按文件登记命中数：新增命中或命中消失都要求复核。
        if "hits" in finding and "hits" in entry:
            if finding["hits"] != entry["hits"]:
                active.append({"rule": "domain-purity:hit-count-changed", "key": finding["key"],
                               "message": f"{finding['file']}: hits {entry['hits']} -> {finding['hits']}; review required"})
            else:
                print(f"registered [{finding['rule']}] {finding['message']} ({entry.get('design_ref','')})")
        else:
            print(f"registered [{finding['rule']}] {finding['message']} ({entry.get('design_ref','')})")
    for key in sorted(stale):
        active.append({"rule": "stale-exception", "key": key,
                       "message": f"registered gap no longer exists; remove {key}"})
    for finding in active:
        print(f"NEW [{finding['rule']}] {finding['message']}")
    print(f"Domain purity: {len(findings) - len([f for f in active if f['rule']!='stale-exception'])} registered gaps, {len(active)} new findings")
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps({"findings": findings, "new": active},
                                          ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return int(bool(active))


if __name__ == "__main__":
    sys.exit(main())
