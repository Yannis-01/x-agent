"""Spec-to-test traceability gate for system_spec behavior clauses.

Authority: AgentDesign 最小AgentCore模块需求规格 (MAC-F-xxx, current) and the
AgentKernel 子模块设计 historical snapshot (AK-F-xxx / UC-AK-xx, chapters 1-10,
kept only as migration reference). The current spec supersedes the snapshot
wherever they conflict (PolicyService as a required port, EventSink as an internal
seam, Cordis as a kernel dependency).

Behavior semantics cannot be checked by static symbol matching; instead this gate
guarantees every must-accept behavior clause has a living acceptance test covering
it. A test declares coverage with a `covers: MAC-F-006, AK-F-009` comment placed
immediately above the test fn (or sdv_dual! macro invocation). Current-scope
coverage is derived two ways:
  * direct    -- `covers: MAC-F-xxx`
  * inherited -- `covers: AK-F-xxx` where LEGACY_TO_CURRENT maps that snapshot
                 clause onto current MAC-F clauses. The snapshot clause itself is
                 still checked as a regression clause so historical tests cannot
                 be deleted silently.
The gate binds each clause to concrete test names and verifies those tests actually
exist in the source (a file reduced to only a covers comment no longer counts as
coverage).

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
SPEC_DIR = "system_spec/内核/执行与调度/Agent运行时"
# Current requirement spec: MAC-F clauses are table rows, not headings.
SPEC_REL = f"{SPEC_DIR}/最小AgentCore模块需求规格.md"
# Historical snapshot (chapters 1-10 are frozen; AK-F / UC-AK headings).
LEGACY_SPEC_REL = f"{SPEC_DIR}/系统设计-内核-执行与调度-AgentKernel子模块设计.md"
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
# Current MAC-F clauses: `| MAC-F-006 | trigger | expected | source | MAC-AC-006 |`
MAC_F_ROW = re.compile(
    r"^\|\s*(MAC-F-\d+)\s*\|\s*([^|]+?)\s*\|\s*([^|]+?)\s*\|\s*([^|]*?)\s*\|\s*(MAC-AC-\d+)([^|]*)\|", re.M)
# Historical snapshot clauses are `### AK-F-001 title` / `#### UC-AK-01 title` headings.
CLAUSE = re.compile(r"^#{3,4}\s+((?:AK-F|UC-AK)-\d+)\s+(.+)$", re.M)
TEST_FN = re.compile(r"#\[(?:tokio::)?test\]\s*(?:async\s+)?fn\s+([A-Za-z_]\w*)")
SDV_DUAL = re.compile(r"sdv_dual!\s*\(\s*([A-Za-z_]\w*)")

# Historical snapshot clause -> current MAC-F clauses whose semantics it exercises.
# Derived from the test names bound under each snapshot clause (AgentCore !782 review).
LEGACY_TO_CURRENT = {
    "AK-F-001": ["MAC-F-001", "MAC-F-018"],   # required ports / pure production deps
    "AK-F-002": ["MAC-F-002"],                 # run admission & identity separation
    "AK-F-003": ["MAC-F-010"],                 # single loop, no duplicate terminal
    "AK-F-005": ["MAC-F-013", "MAC-F-019"],    # preview vs committed facts
    "AK-F-006": ["MAC-F-005"],                 # tool intents committed before gate
    "AK-F-007": ["MAC-F-005"],                 # fixed tool catalog / prepare no side effect
    "AK-F-008": ["MAC-F-007", "MAC-F-008"],    # approval wait / late answer
    "AK-F-009": ["MAC-F-006"],                 # execution gate
    "AK-F-010": ["MAC-F-012"],                 # unknown side effect reconciled
    "AK-F-011": ["MAC-F-011"],                 # pre-wire barrier
    "AK-F-012": ["MAC-F-011"],                 # expected_revision / fencing
    "AK-F-013": ["MAC-F-009"],                 # crash recovery, no replayed side effects
    "AK-F-014": ["MAC-F-013"],                 # commit before publish / dedup window
    "AK-F-015": ["MAC-F-013"],                 # client reconnect state alignment
    "AK-F-016": ["MAC-F-003"],                 # default ContextAssembler
    "AK-F-017": ["MAC-F-010", "MAC-F-014"],    # budget / cancel governance
    "AK-F-018": ["MAC-F-016", "MAC-F-018"],    # cross-host consistency
    "UC-AK-01": ["MAC-F-016", "MAC-F-018"],    # no-cwd multi-turn host
    "UC-AK-02": ["MAC-F-007", "MAC-F-009"],    # approval across restart
    "UC-AK-03": ["MAC-F-014"],                 # cancel / redirect
    "UC-AK-04": ["MAC-F-012"],                 # lost side-effect receipt
    "UC-AK-05": ["MAC-F-013"],                 # dropped ephemeral deltas
    "UC-AK-06": ["MAC-F-005"],                 # mid-run tool update / revocation
}

def design_root():
    env = os.environ.get("CODEAGENT_DESIGN_ROOT")
    if env:
        return Path(env), True
    for name in ("AgentDesign", "CodeAgentDesign"):
        sibling = ROOT.parent / name
        if sibling.is_dir():
            return sibling, False
    return None, False


def _read_clauses(design, rel, pattern, groups):
    path = design / rel
    if not path.is_file():
        return None
    text = path.read_text(encoding="utf-8")
    out = {}
    for m in pattern.finditer(text):
        cid = m.group(1)
        out[cid] = " / ".join(m.group(g).strip() for g in groups if m.group(g))
    return out


def spec_clauses():
    """Return (current MAC-F, legacy AK-F/UC-AK, explicit_root)."""
    design, explicit = design_root()
    if design is None:
        return None, None, False
    current = _read_clauses(design, SPEC_REL, MAC_F_ROW, (2, 3))
    if current is None:
        return None, None, explicit
    legacy = _read_clauses(design, LEGACY_SPEC_REL, CLAUSE, (2,))
    return current, legacy, explicit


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


def bind_coverage(lines):
    """Bind `// covers:` comments to the next test fn / sdv_dual! base name.

    Returns clause -> [base]. Both sdv_dual! layouts are supported:
      sdv_dual!(name, store, { ... })      -- base on the macro line
      sdv_dual!(\n    name,\n    store, ...)   -- base on the following line
    Attributes and blank lines between the comment and the test are skipped; any
    other code line drops the pending comment so it cannot drift onto a later test.
    """
    coverage = {}
    pending = None
    for line in lines:
        stripped = line.lstrip()
        cm = COVERS.search(line)
        if cm and stripped.startswith("//"):
            pending = [c.strip() for c in cm.group(1).split(",")]
            continue
        if pending is None:
            continue
        dm = SDV_DUAL.search(line)
        if dm and stripped.startswith("sdv_dual!("):
            base = dm.group(1)
            for cid in pending:
                coverage.setdefault(cid, []).append(base)
            pending = None
            continue
        if (not stripped or stripped.startswith("#[")
                or stripped.startswith("sdv_dual!(") or stripped == "sdv_dual!("):
            continue
        tm = re.search(r"\bfn\s+([A-Za-z_]\w*)", line)
        if tm:
            base = tm.group(1)
            for cid in pending:
                coverage.setdefault(cid, []).append(base)
            pending = None
            continue
        bm = re.match(r"([A-Za-z_]\w*)\s*,?\s*$", stripped)
        if bm:
            base = bm.group(1)
            for cid in pending:
                coverage.setdefault(cid, []).append(base)
            pending = None
            continue
        pending = None
    return coverage


def discover_tests():
    """Return (real_test_base_names, clause -> [(file, test_base)])."""
    per_target = real_test_names()
    coverage = {}
    for root in TEST_ROOTS:
        if not root.is_dir():
            continue
        for p in sorted(root.rglob("*.rs")):
            rel = p.relative_to(ROOT).as_posix()
            lines = p.read_text(encoding="utf-8-sig").splitlines()
            for cid, bases in bind_coverage(lines).items():
                for base in bases:
                    coverage.setdefault(cid, []).append((rel, base))
    return per_target, coverage


def _target_of(file):
    # 测试文件 stem 即集成测试目标名（sdv_xxx.rs -> sdv_xxx）。
    return Path(file).stem


def _is_live(per_target, file, base):
    target = per_target.get(_target_of(file))
    return bool(target) and base in target


def _inherited(coverage):
    """Expand legacy coverage onto current clauses via LEGACY_TO_CURRENT."""
    out = {}
    for cid, binds in coverage.items():
        for target in LEGACY_TO_CURRENT.get(cid, ()):
            for b in binds:
                if b not in out.setdefault(target, []):
                    out[target].append(b)
    return out


def check(current, legacy, coverage, per_target, baseline):
    findings = []
    required = set(baseline.get("required", list(current)))
    regression = set(baseline.get("regression", []))
    pending = baseline.get("pending", {})
    inherited = _inherited(coverage)

    def live_binds(cid):
        return [(f, t) for f, t in coverage.get(cid, []) if _is_live(per_target, f, t)]

    # current clauses: direct + inherited coverage both count
    for cid in sorted(required):
        if cid not in current:
            findings.append({"rule": "stale-required", "clause": cid,
                             "message": f"{cid}: required clause no longer in spec; update baseline"})
            continue
        direct = live_binds(cid)
        inherited_live = [(f, t) for f, t in inherited.get(cid, []) if _is_live(per_target, f, t)]
        live = direct + [b for b in inherited_live if b not in direct]
        if not live:
            if cid in pending:
                print(f"pending [{cid}] {current[cid]}: {pending[cid]}")
            else:
                findings.append({"rule": "uncovered-clause", "clause": cid,
                                 "message": f"{cid} ({current[cid]}): no living acceptance test declares coverage"})
        else:
            ghost = sorted({f"{f}:{t}" for f, t in coverage.get(cid, []) if not _is_live(per_target, f, t)})
            if ghost:
                findings.append({"rule": "ghost-test", "clause": cid,
                                 "message": f"{cid}: covers binds to absent tests {ghost}"})

    # legacy clauses: regression only -- a bound test must still exist
    if legacy is not None:
        for cid in sorted(regression):
            if cid not in legacy:
                findings.append({"rule": "stale-regression", "clause": cid,
                                 "message": f"{cid}: regression clause no longer in snapshot; update baseline"})
                continue
            binds = coverage.get(cid, [])
            if binds and not live_binds(cid):
                findings.append({"rule": "ghost-test", "clause": cid,
                                 "message": f"{cid}: covers binds to absent tests "
                                            f"{sorted(f'{f}:{t}' for f, t in binds)}"})
            if cid not in LEGACY_TO_CURRENT and binds:
                print(f"note [{cid}] snapshot clause has tests but no MAC-F mapping; treat as regression-only")

    # any covers id must be a known current or legacy clause
    known = set(current) | set(legacy or {})
    for cid in sorted(coverage):
        if cid not in known:
            findings.append({"rule": "invalid-coverage", "clause": cid,
                             "message": f"{cid}: test declares coverage of a clause absent from spec"})
    for cid in sorted(pending):
        if cid in current and (live_binds(cid)
                               or any(_is_live(per_target, f, t) for f, t in inherited.get(cid, []))):
            findings.append({"rule": "stale-pending", "clause": cid,
                             "message": f"{cid}: now covered; remove from pending list"})
    base_clauses = set(baseline.get("clauses", []))
    if base_clauses and set(current) != base_clauses:
        added = sorted(set(current) - base_clauses)
        removed = sorted(base_clauses - set(current))
        findings.append({"rule": "spec-drift", "clause": "*",
                         "message": f"spec clause set changed (added {added}, removed {removed}); review baseline"})
    base_reg = set(baseline.get("regression", []))
    if legacy is not None and base_reg and set(legacy) != base_reg:
        added = sorted(set(legacy) - base_reg)
        removed = sorted(base_reg - set(legacy))
        findings.append({"rule": "spec-drift", "clause": "*",
                         "message": f"legacy snapshot clause set changed (added {added}, removed {removed}); review baseline"})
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
    current, legacy, explicit = spec_clauses()
    if current is None:
        if explicit:
            print("spec-traceability: CODEAGENT_DESIGN_ROOT set but spec page missing", file=sys.stderr)
            return 1
        # no design checkout: check coverage against reviewed in-repo clause set
        current = {c: c for c in baseline.get("clauses", [])}
        legacy = {c: c for c in baseline.get("regression", [])}
        print("spec-traceability: no AgentDesign checkout; checking coverage against reviewed baseline "
              "(spec-drift not verified)")
    if args.update_baseline:
        BASELINE_PATH.write_text(json.dumps(
            {"_comment": "规格条款→验收测试追溯基线。clauses/required 为现行 MAC-F 必验条款；regression 为历史快照 AK-F/UC-AK 回归条款；pending 待补/延期；coverage 绑定文件与测试名。",
             "clauses": sorted(current), "required": sorted(current),
             "regression": sorted(legacy or []),
             "pending": baseline.get("pending", {}),
             "coverage": {k: sorted(set(v)) for k, v in sorted(coverage.items())}},
            ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(f"baseline updated: {len(current)} current + {len(legacy or [])} regression clauses, {len(coverage)} covered")
        return 0
    failed = sorted(t for t, v in per_target.items() if v is None)
    if failed:
        print(f"spec-traceability: cannot list tests for targets {failed} "
              f"(cargo offline cache missing or compile error); aborting to avoid misjudgement",
              file=sys.stderr)
        return 2
    findings = check(current, legacy, coverage, per_target, baseline)
    inherited = _inherited(coverage)

    def _covered(c):
        return any(_is_live(per_target, f, t) for f, t in coverage.get(c, []) + inherited.get(c, []))

    covered = len([c for c in current if _covered(c)])
    for f in findings:
        print(f"[{f['rule']}] {f['message']}")
    print(f"Spec traceability: {len(current)} current clauses, {covered} covered, {len(findings)} findings")
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps(
            {"clauses": current, "legacy": legacy, "coverage": coverage, "findings": findings},
            ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return int(bool(findings))


if __name__ == "__main__":
    sys.exit(main())
