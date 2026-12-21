"""Ratchet gate: crate production size and module-island count may only shrink.

Authority: AgentDesign 开发视图 §13/§14.1/§14.4 and 最小基线 §5. The baseline
(scripts/architecture_ratchet.json) freezes reviewed per-crate line counts and
island counts. Growth beyond the baseline blocks; raising a baseline requires
an architecture review in the same PR explaining why the responsibility needs
more code. Design target values (lines_target/lines_max) take precedence over
the frozen snapshot. Moving code between crates or copying state machines to
satisfy numbers is forbidden by the design and not a valid remediation.

Exit codes: 0 = within baseline, 1 = growth/stale violation, 2 = source error.
"""

import argparse
import importlib.util
import json
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
BASELINE_PATH = Path(__file__).resolve().parent / "architecture_ratchet.json"

_spec = importlib.util.spec_from_file_location(
    "cohesion", Path(__file__).resolve().parent / "analyze_cohesion.py")
CO = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(CO)


def measure():
    current = {}
    for manifest in sorted(ROOT.glob("crates/**/Cargo.toml")):
        if "target" in manifest.parts:
            continue
        result = CO.analyze_crate(manifest.parent)
        if result:
            current[result["crate"]] = result
    return current


def check(current, baseline):
    findings = []
    base = {e["crate"]: e for e in baseline}
    for crate, entry in sorted(base.items()):
        now = current.get(crate)
        if now is None:
            findings.append({"rule": "stale-baseline", "crate": crate,
                             "message": f"{crate}: baseline crate no longer exists; remove its entry"})
            continue
        # size ratchet: growth beyond the frozen snapshot blocks. The design
        # target (lines_target/lines_max) is the migration goal tracked by
        # architecture-constraints; here we only forbid getting *worse* than
        # the reviewed baseline, so existing registered gaps do not double-report.
        frozen = entry["lines"]
        if now["lines"] > frozen:
            findings.append({"rule": "size-growth", "crate": crate,
                             "message": f"{crate}: {now['lines']} lines > frozen baseline {frozen} "
                                        f"(+{now['lines'] - frozen}); review required"})
        # if a design target exists and is already met, the frozen baseline
        # should be lowered to it (ratchet tightens automatically on migration)
        target = entry.get("lines_target", entry.get("lines_max"))
        if target is not None and now["lines"] <= target < frozen:
            findings.append({"rule": "tighten-baseline", "crate": crate,
                             "message": f"{crate}: {now['lines']} lines reached design target {target}; "
                                        f"lower frozen baseline {frozen} to {target}"})
        # island ratchet: every registered crate's island count may only shrink
        if now["islands"] > entry.get("islands", 1):
            findings.append({"rule": "island-growth", "crate": crate,
                             "message": f"{crate}: {now['islands']} islands > baseline {entry['islands']}; "
                                        f"responsibilities must not fragment further"})
    # new crates absent from baseline must be registered
    for crate in sorted(set(current) - set(base)):
        findings.append({"rule": "unregistered-crate", "crate": crate,
                         "message": f"{crate}: new crate must be registered in the ratchet baseline"})
    return findings


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path)
    args = parser.parse_args(argv)
    try:
        baseline = json.loads(BASELINE_PATH.read_text(encoding="utf-8"))["crates"]
        current = measure()
    except (OSError, ValueError, KeyError) as error:
        print(f"ratchet error: {error}", file=sys.stderr)
        return 2
    findings = check(current, baseline)
    for f in findings:
        print(f"[{f['rule']}] {f['message']}")
    print(f"Architecture ratchet: {len(current)} crates measured, {len(findings)} findings")
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps(
            {"measured": len(current), "findings": findings},
            ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return int(bool(findings))


if __name__ == "__main__":
    sys.exit(main())
