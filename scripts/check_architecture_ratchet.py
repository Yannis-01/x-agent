"""Ratchet gate: crate production size and module-island count may only shrink.

Authority: AgentDesign 开发视图 §13/§14.1/§14.4 and 最小基线 §5. The baseline
(scripts/architecture_ratchet.json) freezes reviewed per-crate line counts and
island counts. Growth beyond the baseline blocks; raising a baseline requires
an architecture review in the same PR explaining why the responsibility needs
more code. Design target values (lines_target/lines_max) take precedence over
the frozen snapshot. Moving code between crates or copying state machines to
satisfy numbers is forbidden by the design and not a valid remediation.

Base-relative mode (pre-merge CI): when the checkout is a merge of the PR head
into a moving target branch, growth that the *target* already carries is not the
PR's responsibility. With --base <ref> (or RATCHET_BASE_REF, or an origin/master
that is an ancestor of HEAD) the script measures the same crates at <ref> and
treats max(frozen baseline, measured at base) as the reviewed floor. The PR is
then only blocked for growth beyond what master already has. New crates are still
required to be registered by whichever change introduced them. Debt that master
itself carries above the frozen baseline is reported as `[note:base-debt]` (not a
finding, does not block) so it stays visible on every PR build instead of being
silently absorbed; the strict master-push build is what blocks on it.

Trend measurement: `--snapshot` rewrites scripts/architecture_snapshot.json with the
current per-crate lines/islands (commit it on master). Every run compares against
that snapshot and prints `[trend]` for any crate that grew or shrank since, so growth
inside the remaining baseline headroom is visible instead of silent. Trend lines are
informational and never affect the exit code; the ratchet baseline remains the gate.

Exit codes: 0 = within baseline, 1 = growth/stale violation, 2 = source error.
"""

import argparse
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
BASELINE_PATH = Path(__file__).resolve().parent / "architecture_ratchet.json"
# Committed per-crate measurement used as the trend reference (see --snapshot).
SNAPSHOT_PATH = Path(__file__).resolve().parent / "architecture_snapshot.json"

_spec = importlib.util.spec_from_file_location(
    "cohesion", Path(__file__).resolve().parent / "analyze_cohesion.py")
CO = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(CO)


def measure(root=None):
    root = Path(root) if root else ROOT
    current = {}
    for manifest in sorted(root.glob("crates/**/Cargo.toml")):
        if "target" in manifest.parts:
            continue
        result = CO.analyze_crate(manifest.parent, root)
        if result:
            current[result["crate"]] = result
    return current


def _git(*args, check=True):
    # Git emits UTF-8 (paths, file contents); the platform default codec (GBK on
    # Windows CI runners) would turn undecodable output into None.
    return subprocess.run(["git", *args], cwd=ROOT, capture_output=True, encoding="utf-8",
                          errors="replace", check=check)


def resolve_base(explicit=None):
    """Return the ref whose measurement is already reviewed, or None.

    Priority: --base argument, RATCHET_BASE_REF, MERGE_HEAD (an in-progress
    pre-merge checkout), then origin/master only when HEAD is a *feature branch*
    that already contains it (merge-base == origin/master != HEAD). A checkout of
    master itself never resolves a base, so the master-push build always runs the
    strict single-snapshot mode and is what blocks on master's own ratchet debt.
    A missing or unrelated ref yields None for the same reason.
    """
    for ref in (explicit, os.environ.get("RATCHET_BASE_REF")):
        if ref and _git("rev-parse", "--verify", "--quiet", f"{ref}^{{commit}}", check=False).returncode == 0:
            return ref
    # Absolute git dir: a relative ".git" would be resolved against the test or
    # caller's cwd instead of the repository (MR868-005).
    top = _git("rev-parse", "--absolute-git-dir", check=False)
    merge_head = Path(top.stdout.strip()) / "MERGE_HEAD" if top.returncode == 0 else None
    if merge_head and merge_head.is_file():
        sha = merge_head.read_text(encoding="utf-8").strip()
        if sha:
            # Jenkins checks out the *target* and merges CI_HEAD_SHA with
            # --no-commit, so in a merge_request build MERGE_HEAD is the PR
            # itself and HEAD is the target we must compare against
            # (rit-cac/AgentCore!870). A local "merge master into my branch"
            # has the opposite orientation and keeps using MERGE_HEAD.
            if os.environ.get("CI_EVENT") == "merge_request" and sha == os.environ.get("CI_HEAD_SHA"):
                target = _git("rev-parse", "--verify", "HEAD", check=False)
                if target.returncode:
                    raise ValueError("cannot resolve the pre-merge target HEAD")
                return target.stdout.strip()
            return sha
    if _git("rev-parse", "--verify", "--quiet", "origin/master^{commit}", check=False).returncode != 0:
        return None
    head = _git("rev-parse", "HEAD").stdout.strip()
    master = _git("rev-parse", "origin/master").stdout.strip()
    merge_base = _git("merge-base", "origin/master", "HEAD", check=False)
    if merge_base.returncode != 0:
        return None
    base = merge_base.stdout.strip()
    # HEAD must *contain* all of origin/master (merge-base == origin/master) and
    # differ from it. A master checkout (HEAD == origin/master) stays strict; a
    # branch that forked before master moved (merge-base != origin/master) must
    # not borrow growth master has not yet merged into it.
    if base == master and base != head:
        return "origin/master"
    return None


def measure_at(ref):
    """Measure every crate at <ref> in a throwaway detached worktree."""
    with tempfile.TemporaryDirectory(prefix="ratchet-base-") as tmp:
        probe = subprocess.run(["git", "worktree", "add", "--detach", "--quiet", tmp, ref],
                               cwd=ROOT, capture_output=True, text=True)
        if probe.returncode != 0:
            raise ValueError(f"cannot check out base ref {ref}: {probe.stderr.strip()}")
        try:
            return measure(tmp)
        finally:
            subprocess.run(["git", "worktree", "remove", "--force", "--quiet", tmp],
                           cwd=ROOT, capture_output=True)


def base_debt(current, baseline, reviewed=None, blocking=False):
    """Growth the base ref already carries above the frozen baseline.

    Returned separately from check(): these are not violations of *this* change,
    but they must stay visible so master's own ratchet debt is not hidden by the
    base-relative mode. With `blocking=True` they are emitted as findings instead
    of notes -- used when the change itself edits the baseline file (so it cannot
    merge with a stale floor) or when the master push gate runs.
    """
    notes = []
    reviewed = reviewed or {}
    base = {e["crate"]: e for e in baseline}
    rule = "stale-baseline-floor" if blocking else "base-debt"
    for crate, seen in sorted(reviewed.items()):
        entry = base.get(crate)
        now = current.get(crate)
        # When blocking, only debt that still exists in the merge result counts.
        # A change that shrank the crate (or deleted it together with its
        # baseline entry) has already paid the debt and must not be told to
        # restore the old numbers (MR868-011).
        effective = now if (blocking and now is not None) else seen
        if entry is None:
            if blocking and now is None:
                continue  # deleted by this change; nothing to register
            notes.append({"rule": rule, "crate": crate,
                          "message": f"{crate}: crate exists on base but is not registered in the "
                                     f"frozen baseline ({effective['lines']} lines); register it in this change"})
            continue
        if effective["lines"] > entry["lines"]:
            hint = (f"; align baseline to {effective['lines']}" if blocking else
                    "; tracked by the master push gate, not attributed to this change")
            notes.append({"rule": rule, "crate": crate,
                          "message": f"{crate}: base already {seen['lines']} lines > frozen baseline "
                                     f"{entry['lines']} (+{effective['lines'] - entry['lines']}){hint}"})
        if effective.get("islands", 1) > entry.get("islands", 1):
            notes.append({"rule": rule, "crate": crate,
                          "message": f"{crate}: base already {seen['islands']} islands > baseline "
                                     f"{entry.get('islands', 1)}"
                                     + ("; align baseline" if blocking else "; tracked by the master push gate")})
        if entry.get("pub_fanout") is not None and effective.get("pub_fanout", 0) > entry["pub_fanout"]:
            notes.append({"rule": rule, "crate": crate,
                          "message": f"{crate}: base already pub_fanout {seen['pub_fanout']} > baseline "
                                     f"{entry['pub_fanout']}"
                                     + ("; align baseline" if blocking else "; tracked by the master push gate")})
    return notes


def baseline_edited(base_ref, baseline):
    """True when the baseline the gate actually reads differs from the base ref.

    Compares content, not commits: in a pre-merge workspace the baseline edits can
    live only in the index or work tree, and `git diff base...HEAD` would miss
    them (MR868-012). `baseline` is the parsed list main() is about to use.
    """
    if not base_ref:
        return False
    shown = _git("show", f"{base_ref}:{BASELINE_PATH.relative_to(ROOT).as_posix()}", check=False)
    if shown.returncode != 0:
        return True  # base has no baseline file at all -> this change introduces/edits it
    try:
        return json.loads(shown.stdout)["crates"] != baseline
    except (ValueError, KeyError):
        return True


def check(current, baseline, reviewed=None):
    """`reviewed` maps crate -> {"lines", "islands"} already accepted on the base
    ref; growth up to that floor is not attributed to the current change."""
    findings = []
    base = {e["crate"]: e for e in baseline}
    reviewed = reviewed or {}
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
        floor = max(entry["lines"], reviewed.get(crate, {}).get("lines", 0))
        if now["lines"] > floor:
            findings.append({"rule": "size-growth", "crate": crate,
                             "message": f"{crate}: {now['lines']} lines > frozen baseline {floor} "
                                        f"(+{now['lines'] - floor}); review required"})
        # if a design target exists and is already met, the frozen baseline
        # should be lowered to it (ratchet tightens automatically on migration)
        target = entry.get("lines_target", entry.get("lines_max"))
        if target is not None and now["lines"] <= target < entry["lines"]:
            findings.append({"rule": "tighten-baseline", "crate": crate,
                             "message": f"{crate}: {now['lines']} lines reached design target {target}; "
                                        f"lower frozen baseline {entry['lines']} to {target}"})
        # island ratchet: every registered crate's island count may only shrink
        island_floor = max(entry.get("islands", 1), reviewed.get(crate, {}).get("islands", 0))
        if now["islands"] > island_floor:
            findings.append({"rule": "island-growth", "crate": crate,
                             "message": f"{crate}: {now['islands']} islands > baseline {island_floor}; "
                                        f"responsibilities must not fragment further"})
        # public-surface fan-out ratchet: the crate root may re-export from fewer or
        # equal top-level modules, never more. Entries without the field predate the
        # metric and are back-filled by --snapshot/--write-baseline, not blocked.
        fan_base = entry.get("pub_fanout")
        if fan_base is not None:
            fan_floor = max(fan_base, reviewed.get(crate, {}).get("pub_fanout", 0))
            if now.get("pub_fanout", 0) > fan_floor:
                findings.append({"rule": "fanout-growth", "crate": crate,
                                 "message": f"{crate}: pub_fanout {now['pub_fanout']} > baseline {fan_floor}; "
                                            f"the crate root must not widen its public surface"})
    # new crates absent from baseline must be registered
    for crate in sorted(set(current) - set(base)):
        if crate in reviewed:
            # introduced on the base ref, not by this change; still registered
            # there so the baseline on master is authoritative.
            continue
        findings.append({"rule": "unregistered-crate", "crate": crate,
                         "message": f"{crate}: new crate must be registered in the ratchet baseline"})
    # A crate registered without pub_fanout would be exempt from the fan-out
    # ratchet forever (MR868-013). Only legacy entries present on the base ref
    # may lack the field.
    for crate, entry in sorted(base.items()):
        if entry.get("pub_fanout") is None and crate not in reviewed:
            findings.append({"rule": "missing-fanout-baseline", "crate": crate,
                             "message": f"{crate}: newly registered crate must declare pub_fanout "
                                        f"(current measurement {current.get(crate, {}).get('pub_fanout', 0)})"})
    return findings


def _load_snapshot():
    """Parse architecture_snapshot.json and validate the per-crate field types.

    Raises ValueError with the offending crate/key so the caller can print a
    useful hint instead of failing later inside trend()'s arithmetic.
    """
    doc = json.loads(SNAPSHOT_PATH.read_text(encoding="utf-8"))
    crates = doc["crates"]
    if not isinstance(crates, dict):
        raise ValueError("snapshot 'crates' must be an object")
    for crate, entry in crates.items():
        if not isinstance(entry, dict):
            raise ValueError(f"snapshot entry {crate} must be an object")
        for key in ("lines", "islands"):
            if key in entry and (isinstance(entry[key], bool) or not isinstance(entry[key], int)):
                raise ValueError(f"snapshot entry {crate}.{key} must be an integer, got {entry[key]!r}")
    return crates


def trend(current, snapshot):
    """Per-crate deltas against the committed measurement snapshot.

    Informational only: shows growth that still fits under the baseline (which the
    ratchet cannot see) and shrinkage worth tightening. Iterates the *union* of
    snapshot and current paths so a removed crate is reported as a negative delta
    rather than silently dropped; a renamed directory shows as one removal plus
    one addition. Sorted by growth first.
    """
    rows = []
    for crate in sorted(set(current) | set(snapshot)):
        now = current.get(crate)
        was = snapshot.get(crate)
        if now is not None and was is None:
            rows.append({"crate": crate, "lines": now["lines"], "was": None, "delta": now["lines"],
                         "islands": now["islands"], "islands_was": None})
            continue
        if now is None:
            rows.append({"crate": crate, "lines": None, "was": was["lines"], "delta": -was["lines"],
                         "islands": None, "islands_was": was.get("islands")})
            continue
        d = now["lines"] - was["lines"]
        di = now["islands"] - was.get("islands", now["islands"])
        df = now.get("pub_fanout", 0) - was.get("pub_fanout", now.get("pub_fanout", 0))
        if d or di or df:
            rows.append({"crate": crate, "lines": now["lines"], "was": was["lines"], "delta": d,
                         "islands": now["islands"], "islands_was": was.get("islands"),
                         "fanout": now.get("pub_fanout"), "fanout_was": was.get("pub_fanout")})
    rows.sort(key=lambda r: (-r["delta"], r["crate"]))
    return rows


def write_snapshot(current):
    snap = {c: {"lines": m["lines"], "islands": m["islands"], "pub_fanout": m.get("pub_fanout", 0)}
            for c, m in sorted(current.items())}
    SNAPSHOT_PATH.write_text(json.dumps(
        {"_comment": "Per-crate measurement snapshot for trend reporting. Refresh with "
                     "`python scripts/check_architecture_ratchet.py --snapshot` on master and commit; "
                     "informational only, the ratchet baseline is the gate.",
         "crates": snap}, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path)
    parser.add_argument("--base", help="ref whose growth is already reviewed "
                                       "(default: RATCHET_BASE_REF, MERGE_HEAD, else origin/master if HEAD is ahead)")
    parser.add_argument("--snapshot", action="store_true",
                        help="rewrite scripts/architecture_snapshot.json from the current measurement and exit")
    parser.add_argument("--no-trend", action="store_true", help="skip trend comparison against the snapshot")
    args = parser.parse_args(argv)
    try:
        baseline = json.loads(BASELINE_PATH.read_text(encoding="utf-8"))["crates"]
        current = measure()
        reviewed = None
        base_ref = resolve_base(args.base)
        if base_ref:
            reviewed = measure_at(base_ref)
    except (OSError, ValueError, KeyError) as error:
        print(f"ratchet error: {error}", file=sys.stderr)
        return 2
    if args.snapshot:
        write_snapshot(current)
        print(f"Architecture snapshot written: {len(current)} crates -> {SNAPSHOT_PATH.name}")
        return 0
    findings = check(current, baseline, reviewed)
    blocking_debt = reviewed is not None and baseline_edited(base_ref, baseline)
    debt = base_debt(current, baseline, reviewed, blocking=blocking_debt) if reviewed is not None else []
    findings.extend(debt) if blocking_debt else None
    moves, trend_error = [], None
    if not args.no_trend and SNAPSHOT_PATH.is_file():
        try:
            snapshot = _load_snapshot()
            moves = trend(current, snapshot)
        except (OSError, ValueError, KeyError, TypeError) as error:
            # The snapshot is informational: a malformed file must be reported
            # but must never stop the ratchet result or the report from being
            # written.
            trend_error = f"{type(error).__name__}: {error}"
            moves = []
    for f in findings:
        print(f"[{f['rule']}] {f['message']}")
    for n in (debt if not blocking_debt else []):
        print(f"[note:{n['rule']}] {n['message']}")
    if blocking_debt and debt:
        print("[hint] this change edits the ratchet baseline, so master's outstanding growth "
              "must be aligned here rather than deferred to the master push gate")
    if trend_error:
        print(f"[warning:trend-snapshot] ignored malformed {SNAPSHOT_PATH.name}: {trend_error}; "
              f"refresh it with --snapshot")
    grown = sum(1 for m in moves if m["delta"] > 0)
    shrunk = sum(1 for m in moves if m["delta"] < 0)
    for m in moves:
        if m["was"] is None:
            print(f"[trend:new] {m['crate']}: {m['lines']} lines (not in snapshot)")
        elif m["lines"] is None:
            print(f"[trend:removed] {m['crate']}: {m['was']} lines -> removed ({m['delta']:+d})")
        else:
            print(f"[trend] {m['crate']}: {m['was']} -> {m['lines']} lines ({m['delta']:+d})"
                  + (f", islands {m['islands_was']} -> {m['islands']}" if m["islands"] != m["islands_was"] else "")
                  + (f", pub_fanout {m.get('fanout_was')} -> {m.get('fanout')}"
                     if m.get("fanout") != m.get("fanout_was") else ""))
    scope = f", base {base_ref}" if reviewed is not None else ""
    trend_s = f", trend {grown} grew / {shrunk} shrank" if moves or SNAPSHOT_PATH.is_file() else ""
    print(f"Architecture ratchet: {len(current)} crates measured, {len(findings)} findings, "
          f"{len(debt)} base-debt notes{trend_s}{scope}")
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps(
            {"measured": len(current), "findings": findings, "base_debt": debt,
             "trend": moves, "trend_error": trend_error,
             "crates": {c: {"lines": m["lines"], "islands": m["islands"], "pub_fanout": m.get("pub_fanout", 0)}
                        for c, m in sorted(current.items())},
             "base": base_ref if reviewed is not None else None},
            ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return int(bool(findings))


if __name__ == "__main__":
    sys.exit(main())
