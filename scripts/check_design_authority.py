"""Verify the AgentDesign authority pages exist and contain the reviewed clauses.

Authority: architecture-constraint-checklist design-authority gate. The architecture
gates cite AgentDesign as the single source of truth; this gate checks that the cited
pages exist in the design checkout and still contain the key clauses, so a design
rename/removal cannot silently invalidate the gates.

Pages checked:
- arch_spec/最小AgentCore目标架构基线.md: agent-core-kernel, A-CORE-01
- arch_spec/4+1视图/CodeAgent-code-view.md: 依赖方向与边界
- system_spec/.../AgentKernel子模块设计.md: AgentKernel, ModelPort/ToolPort/RunStore/EventSink

Design root: CODEAGENT_DESIGN_ROOT env, or sibling AgentDesign/CodeAgentDesign checkout.
When no design checkout is present (CI), the gate prints a skip notice and passes;
on a linked checkout it enforces. Exit codes: 0 ok/skip, 1 missing clause, 2 error.
"""

import argparse
import json
import os
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]

DESIGN_PAGES = (
    ("arch_spec/最小AgentCore目标架构基线.md", ("agent-core-kernel", "A-CORE-01")),
    ("arch_spec/4+1视图/CodeAgent-code-view.md", ("依赖方向与边界",)),
    ("system_spec/内核/执行与调度/Agent运行时/系统设计-内核-执行与调度-AgentKernel子模块设计.md",
     ("AgentKernel", "ModelPort", "ToolPort", "RunStore", "EventSink")),
)


def design_root():
    env = os.environ.get("CODEAGENT_DESIGN_ROOT")
    if env:
        return Path(env)
    for name in ("AgentDesign", "CodeAgentDesign"):
        sibling = ROOT.parent / name
        if sibling.is_dir():
            return sibling
    return None


def check(design):
    findings = []
    for page, needles in DESIGN_PAGES:
        path = design / page
        if not path.is_file():
            findings.append({"rule": "design-page-missing", "message": f"design page missing: {page}"})
            continue
        text = path.read_text(encoding="utf-8")
        for needle in needles:
            if needle not in text:
                findings.append({"rule": "design-clause-missing",
                                 "message": f"{page}: reviewed clause '{needle}' not found"})
    return findings


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path)
    args = parser.parse_args(argv)
    design = design_root()
    if design is None:
        print("design-authority: AgentDesign checkout not found; skipped (set CODEAGENT_DESIGN_ROOT to enforce)")
        return 0
    try:
        findings = check(design)
    except OSError as error:
        print(f"design-authority error: {error}", file=sys.stderr)
        return 2
    for f in findings:
        print(f"[{f['rule']}] {f['message']}")
    print(f"Design authority: {len(DESIGN_PAGES)} pages checked, {len(findings)} findings")
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps({"findings": findings}, ensure_ascii=False, indent=2) + "\n",
                               encoding="utf-8")
    return int(bool(findings))


if __name__ == "__main__":
    sys.exit(main())
