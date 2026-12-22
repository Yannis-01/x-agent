"""Ratchet gate for cross-plugin Service dependencies (logical view 插件依赖关系).

Authority: AgentDesign 逻辑视图「插件依赖关系」— consumers obtain services via
Service slots (require/optional InjectSpec), never by referencing the provider
implementation. The reviewed baseline (scripts/service_dependencies.json) freezes
each plugin's declared require/optional service set. New required dependencies
change startup ordering and coupling; by default they are reported as
`[note:...]` and never fail the build (measurement only). Pass `--enforce` to
turn findings into failures; the baseline may only be relaxed through review. Service names are matched by their terminal identifier.

This complements architecture-constraints (Cargo path edges): a plugin may consume
another plugin's service through a contract trait without a path dependency, and
that logical coupling is what this gate tracks.

Exit codes: 0 = done (findings are informational), 1 = violation with --enforce, 2 = source error.
"""

import argparse
import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from collections import defaultdict

ROOT = Path(__file__).resolve().parents[1]
BASELINE_PATH = Path(__file__).resolve().parent / "service_dependencies.json"

# Cordis exposes four injection entry points; `require_in` / `optional_in` take
# an extra context argument, `*_configured` take a config value. All of them are
# dependency declarations and must be counted, otherwise a plugin could declare
# every dependency through the uncounted variant and pass with an empty baseline.
REQ = re.compile(
    r"\.(?:require|require_in|require_configured)::<\s*([A-Za-z_][\w:]*)\s*>")
OPT = re.compile(
    r"\.(?:optional|optional_in|optional_configured)::<\s*([A-Za-z_][\w:]*)\s*>")


def strip_comments(text):
    text = re.sub(r"//[^\n]*", "", text)
    text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
    return text


def measure(root=None):
    root = Path(root) if root else ROOT
    plugin_root = root / "crates/core/plugins"
    decl = defaultdict(lambda: {"require": set(), "optional": set()})
    for manifest in plugin_root.rglob("Cargo.toml"):
        crate = manifest.parent
        src = crate / "src"
        if not src.is_dir():
            continue
        pid = crate.name.replace("-", "_")
        for p in src.rglob("*.rs"):
            text = strip_comments(p.read_text(encoding="utf-8-sig"))
            for m in REQ.findall(text):
                decl[pid]["require"].add(m.split("::")[-1])
            for m in OPT.findall(text):
                decl[pid]["optional"].add(m.split("::")[-1])
    return {k: {"require": sorted(v["require"]), "optional": sorted(v["optional"])}
            for k, v in decl.items()}


def base_debt(current, baseline, reviewed=None):
    """Declarations the base ref already carries beyond the frozen baseline.

    Reported as notes, not findings: they are master's debt and stay visible on
    every PR build; the strict master-push build is what blocks on them.
    """
    notes = []
    reviewed = reviewed or {}
    base = {e["plugin"]: e for e in baseline}
    for pid, seen in sorted(reviewed.items()):
        entry = base.get(pid)
        if entry is None:
            if seen["require"] or seen["optional"]:
                notes.append({"rule": "base-debt", "plugin": pid,
                              "message": f"{pid}: plugin declares services on base but is not registered in the "
                                         f"frozen baseline; master must register it"})
            continue
        extra_req = sorted(set(seen["require"]) - set(entry["require"]))
        extra_opt = sorted(set(seen["optional"]) - set(entry["optional"]))
        if extra_req or extra_opt:
            notes.append({"rule": "base-debt", "plugin": pid,
                          "message": f"{pid}: base already declares beyond baseline "
                                     f"(required {extra_req}, optional {extra_opt}); tracked by the master push gate"})
    return notes


def check(current, baseline, reviewed=None):
    """`reviewed` is the declaration set already accepted on the base ref (see
    check_architecture_ratchet.resolve_base); dependencies master already carries
    are not attributed to the current change."""
    findings = []
    base = {e["plugin"]: e for e in baseline}
    reviewed = reviewed or {}
    for pid, entry in sorted(base.items()):
        now = current.get(pid)
        if now is None:
            findings.append({"rule": "stale-service-baseline", "plugin": pid,
                             "message": f"{pid}: baseline plugin no longer declares services; remove entry"})
            continue
        seen = reviewed.get(pid, {"require": [], "optional": []})
        new_req = set(now["require"]) - set(entry["require"]) - set(seen["require"])
        if new_req:
            findings.append({"rule": "new-required-service", "plugin": pid,
                             "message": f"{pid}: new required services {sorted(new_req)}; "
                                        f"startup coupling change requires review"})
        new_opt = set(now["optional"]) - set(entry["optional"]) - set(seen["optional"])
        if new_opt:
            findings.append({"rule": "new-optional-service", "plugin": pid,
                             "message": f"{pid}: new optional services {sorted(new_opt)}; review required"})
    for pid in sorted(set(current) - set(base)):
        if current[pid]["require"] or current[pid]["optional"]:
            if pid in reviewed:
                continue  # declared on the base ref; master's baseline is authoritative
            findings.append({"rule": "unregistered-service-decl", "plugin": pid,
                             "message": f"{pid}: new service declarations must be registered in baseline"})
    return findings


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path)
    parser.add_argument("--base", help="ref whose declarations are already reviewed "
                                       "(default: RATCHET_BASE_REF, MERGE_HEAD, else origin/master if ancestor)")
    parser.add_argument("--enforce", action="store_true",
                        help="exit 1 on findings. Default is measurement-only.")
    args = parser.parse_args(argv)
    try:
        baseline = json.loads(BASELINE_PATH.read_text(encoding="utf-8"))["plugins"]
        current = measure()
        reviewed, base_ref = None, None
        spec = importlib.util.spec_from_file_location(
            "ratchet", Path(__file__).resolve().parent / "check_architecture_ratchet.py")
        rt = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(rt)
        base_ref = rt.resolve_base(args.base)
        if base_ref:
            with tempfile.TemporaryDirectory(prefix="svcdeps-base-") as tmp:
                probe = subprocess.run(["git", "worktree", "add", "--detach", "--quiet", tmp, base_ref],
                                       cwd=ROOT, capture_output=True, text=True)
                if probe.returncode != 0:
                    raise ValueError(f"cannot check out base ref {base_ref}: {probe.stderr.strip()}")
                try:
                    reviewed = measure(tmp)
                finally:
                    subprocess.run(["git", "worktree", "remove", "--force", "--quiet", tmp],
                                   cwd=ROOT, capture_output=True)
    except (OSError, ValueError, KeyError) as error:
        print(f"service-deps error: {error}", file=sys.stderr)
        return 2
    findings = check(current, baseline, reviewed)
    debt = base_debt(current, baseline, reviewed) if reviewed is not None else []
    for f in findings:
        print(f"[{'finding' if args.enforce else 'note'}:{f['rule']}] {f['message']}")
    for n in debt:
        print(f"[note:{n['rule']}] {n['message']}")
    scope = f", base {base_ref}" if reviewed is not None else ""
    mode = "" if args.enforce else " (measurement only, --enforce to block)"
    print(f"Service dependencies: {len(current)} plugins measured, {len(findings)} findings, "
          f"{len(debt)} base-debt notes{scope}{mode}")
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps({"measured": len(current), "findings": findings,
                                           "base_debt": debt,
                                           "base": base_ref if reviewed is not None else None},
                                          ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return int(bool(findings)) if args.enforce else 0


if __name__ == "__main__":
    sys.exit(main())
