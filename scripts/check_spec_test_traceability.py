"""Spec-to-test traceability gate for system_spec / function_spec behavior clauses.

Authority: AgentDesign system_spec AgentKernel 子模块设计 (AK-F-xxx / UC-AK-xx).
Behavior semantics cannot be checked by static symbol matching; instead this gate
guarantees every must-accept behavior clause has a living acceptance test covering
it. A test declares coverage with a `covers: AK-F-009, UC-AK-02` comment placed
immediately above the test fn (or sdv_dual! macro invocation). The gate binds each
clause to concrete test names and verifies those tests actually exist in the source
(a file reduced to only a covers comment no longer counts as coverage).

Design root resolution shares check_design_authority: CODEAGENT_DESIGN_ROOT env or a
sibling AgentDesign/CodeAgentDesign checkout. When no design checkout is present the
gate still checks coverage/pending against the reviewed in-repo clause baseline and
only notes that spec-drift cannot be verified; an explicitly provided design root
whose pages are missing fails.

Exit codes: 0 = covered, 1 = uncovered/invalid/drift/ghost-test, 2 = source error.
"""

import argparse
import json
import os
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
BASELINE_PATH = Path(__file__).resolve().parent / "spec_test_traceability.json"
SPEC_REL = "system_spec/内核/执行与调度/Agent运行时/系统设计-内核-执行与调度-AgentKernel子模块设计.md"
TEST_ROOTS = (
    ROOT / "crates/core/plugins/execution-and-scheduling/agent-kernel/tests",
    ROOT / "crates/common/agent-core-kernel/tests",
)
# (package, integration test target) pairs whose compiled tests provide coverage.
TEST_TARGETS = (
    ("codeagent-plugin-agent-kernel", "sdv_admission_control"),
    ("codeagent-plugin-agent-kernel", "sdv_admit"),
    ("codeagent-plugin-agent-kernel", "sdv_barrier"),
    ("codeagent-plugin-agent-kernel", "sdv_commit"),
    ("codeagent-plugin-agent-kernel", "sdv_cross_host"),
    ("codeagent-plugin-agent-kernel", "sdv_digest_vectors"),
    ("codeagent-plugin-agent-kernel", "sdv_fault"),
    ("codeagent-plugin-agent-kernel", "sdv_gate"),
    ("codeagent-plugin-agent-kernel", "sdv_golden"),
    ("codeagent-plugin-agent-kernel", "sdv_loop_hooks"),
    ("codeagent-plugin-agent-kernel", "sdv_mirror"),
    ("codeagent-plugin-agent-kernel", "sdv_perf"),
    ("codeagent-plugin-agent-kernel", "sdv_publication"),
    ("codeagent-plugin-agent-kernel", "sdv_publish_coordinator"),
    ("codeagent-plugin-agent-kernel", "sdv_resume"),
    ("codeagent-plugin-agent-kernel", "sdv_scans"),
    ("codeagent-plugin-agent-kernel", "sdv_sqlite_persistence"),
    ("codeagent-plugin-agent-kernel", "sdv_static_boundary"),
)
COVERS = re.compile(r"covers:\s*([A-Z][A-Z0-9-]*(?:\s*,\s*[A-Z][A-Z0-9-]*)*)")
CLAUSE = re.compile(r"^#{3,4}\s+((?:AK-F|UC-AK)-\d+)\s+(.+)$", re.M)
TEST_FN = re.compile(r"#\[(?:tokio::)?test\]\s*(?:async\s+)?fn\s+([A-Za-z_]\w*)")
SDV_DUAL = re.compile(r"sdv_dual!\s*\(\s*([A-Za-z_]\w*)")


def design_root():
    env = os.environ.get("CODEAGENT_DESIGN_ROOT")
    if env:
        return Path(env), True
    for name in ("AgentDesign", "CodeAgentDesign"):
        sibling = ROOT.parent / name
        if sibling.is_dir():
            return sibling, False
    return None, False


def spec_clauses():
    design, explicit = design_root()
    if design is None:
        return None, False
    path = design / SPEC_REL
    if not path.is_file():
        return None, explicit
    return {m.group(1): m.group(2).strip() for m in CLAUSE.finditer(path.read_text(encoding="utf-8"))}, explicit


def real_test_names():
    """Ask Cargo for the tests it actually compiles (cargo test -- --list).

    A commented-out or #[cfg(any())]-disabled fn is not a test; only the compiled
    test binary's listing counts. sdv_dual! expands to <base>::memory / ::sqlite,
    so we record the base name as well as the full paths.
    """
    import subprocess
    import os
    # 按目标记录真实测试 base 名：同名函数跨目标不能互相冒充覆盖。
    per_target = {}
    # 确保 cargo 重编：增量缓存可能因 mtime 未变而跑旧二进制，列出过时测试清单。
    for root in TEST_ROOTS:
        if root.is_dir():
            for src in root.rglob("*.rs"):
                os.utime(src, None)
    for pkg, test in TEST_TARGETS:
        bases = set()
        try:
            out = subprocess.run(
                ["cargo", "test", "--offline", "-p", pkg, "--test", test, "--", "--list"],
                cwd=ROOT, capture_output=True, text=True, encoding="utf-8", timeout=600)
        except (OSError, subprocess.TimeoutExpired):
            per_target[test] = None
            continue
        if out.returncode != 0:
            per_target[test] = None
            continue
        for line in out.stdout.splitlines():
            if line.endswith(": test"):
                full = line[:-len(": test")].strip()
                bases.add(full.split("::")[0])
        per_target[test] = bases
    return per_target


def discover_tests():
    """Return (real_test_base_names, clause -> [(file, test_base)]).

    Coverage is bound to the test fn / sdv_dual! base name immediately following a
    `// covers:` comment. Binding is validated against Cargo's real test listing,
    so comments or disabled functions cannot provide coverage.
    """
    per_target = real_test_names()
    coverage = {}
    for root in TEST_ROOTS:
        if not root.is_dir():
            continue
        for p in sorted(root.rglob("*.rs")):
            rel = p.relative_to(ROOT).as_posix()
            lines = p.read_text(encoding="utf-8-sig").splitlines()
            pending = None
            for line in lines:
                stripped = line.lstrip()
                cm = COVERS.search(line)
                if cm and stripped.startswith("//"):
                    pending = [c.strip() for c in cm.group(1).split(",")]
                    continue
                if pending is None:
                    continue
                # skip attribute / macro-opening / blank lines while seeking the fn or sdv base
                if (not stripped or stripped.startswith("#[")
                        or stripped.startswith("sdv_dual!(") or stripped == "sdv_dual!("):
                    continue
                tm = re.search(r"\bfn\s+([A-Za-z_]\w*)", line)
                if tm:
                    base = tm.group(1)
                    for cid in pending:
                        coverage.setdefault(cid, []).append((rel, base))
                    pending = None
                    continue
                # sdv_dual base name on its own line (macro opened on previous line)
                bm = re.match(r"([A-Za-z_]\w*)\s*,?\s*$", stripped)
                if bm:
                    base = bm.group(1)
                    for cid in pending:
                        coverage.setdefault(cid, []).append((rel, base))
                    pending = None
                    continue
                pending = None
    return per_target, coverage


def _target_of(file):
    # 测试文件 stem 即集成测试目标名（sdv_xxx.rs -> sdv_xxx）。
    return Path(file).stem


def _is_live(per_target, file, base):
    target = per_target.get(_target_of(file))
    return bool(target) and base in target


def check(clauses, coverage, per_target, baseline):
    findings = []
    required = set(baseline.get("required", list(clauses)))
    pending = baseline.get("pending", {})
    for cid in sorted(required):
        if cid not in clauses:
            findings.append({"rule": "stale-required", "clause": cid,
                             "message": f"{cid}: required clause no longer in spec; update baseline"})
            continue
        binds = coverage.get(cid, [])
        live = [(f, t) for f, t in binds if _is_live(per_target, f, t)]
        if not live:
            if cid in pending:
                print(f"pending [{cid}] {clauses[cid]}: {pending[cid]}")
            else:
                findings.append({"rule": "uncovered-clause", "clause": cid,
                                 "message": f"{cid} ({clauses[cid]}): no living acceptance test declares coverage"})
        elif len(live) < len(binds):
            ghost = sorted({f"{f}:{t}" for f, t in binds if not _is_live(per_target, f, t)})
            findings.append({"rule": "ghost-test", "clause": cid,
                             "message": f"{cid}: covers binds to absent tests {ghost}"})
    for cid in sorted(coverage):
        if cid not in clauses:
            findings.append({"rule": "invalid-coverage", "clause": cid,
                             "message": f"{cid}: test declares coverage of a clause absent from spec"})
    for cid in sorted(pending):
        if any(_is_live(per_target, f, t) for f, t in coverage.get(cid, [])):
            findings.append({"rule": "stale-pending", "clause": cid,
                             "message": f"{cid}: now covered; remove from pending list"})
    base_clauses = set(baseline.get("clauses", []))
    if base_clauses and set(clauses) != base_clauses:
        added = sorted(set(clauses) - base_clauses)
        removed = sorted(base_clauses - set(clauses))
        findings.append({"rule": "spec-drift", "clause": "*",
                         "message": f"spec clause set changed (added {added}, removed {removed}); review baseline"})
    return findings


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path)
    parser.add_argument("--update-baseline", action="store_true")
    args = parser.parse_args(argv)
    try:
        baseline = json.loads(BASELINE_PATH.read_text(encoding="utf-8")) if BASELINE_PATH.is_file() else {}
        per_target, coverage = discover_tests()
    except (OSError, ValueError) as error:
        print(f"spec-traceability error: {error}", file=sys.stderr)
        return 2
    clauses, explicit = spec_clauses()
    if clauses is None:
        if explicit:
            print("spec-traceability: CODEAGENT_DESIGN_ROOT set but spec page missing", file=sys.stderr)
            return 1
        # no design checkout: check coverage against reviewed in-repo clause set
        clauses = {c: c for c in baseline.get("clauses", [])}
        print("spec-traceability: no AgentDesign checkout; checking coverage against reviewed baseline "
              "(spec-drift not verified)")
    if args.update_baseline:
        BASELINE_PATH.write_text(json.dumps(
            {"_comment": "规格条款→验收测试追溯基线。required 必须验收；pending 待补；coverage 绑定文件与测试名。",
             "clauses": sorted(clauses), "required": sorted(clauses),
             "pending": baseline.get("pending", {}),
             "coverage": {k: sorted(set(v)) for k, v in sorted(coverage.items())}},
            ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(f"baseline updated: {len(clauses)} clauses, {len(coverage)} covered")
        return 0
    failed = sorted(t for t, v in per_target.items() if v is None)
    if failed:
        print(f"spec-traceability: cannot list tests for targets {failed} "
              f"(cargo offline cache missing or compile error); aborting to avoid misjudgement",
              file=sys.stderr)
        return 2
    findings = check(clauses, coverage, per_target, baseline)
    covered = len([c for c in clauses if any(_is_live(per_target, f, t) for f, t in coverage.get(c, []))])
    for f in findings:
        print(f"[{f['rule']}] {f['message']}")
    print(f"Spec traceability: {len(clauses)} clauses, {covered} covered, {len(findings)} findings")
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps(
            {"clauses": clauses, "coverage": coverage, "findings": findings},
            ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return int(bool(findings))


if __name__ == "__main__":
    sys.exit(main())
