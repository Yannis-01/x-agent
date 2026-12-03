"""Compare BotGate run diagnostics using their check, message and Git-mapped source location."""
from bisect import bisect_right
from collections import defaultdict, deque
import os
import re
import subprocess


def run_steps(report):
    steps = {}
    for entry in report.get("steps", []):
        if entry.get("phase") != "run" or entry.get("component") == "metric":
            continue
        name = entry.get("name")
        if not name:
            raise ValueError("BotGate 报告缺少检查名称")
        previous = steps.get(name)
        if previous and previous.get("attempt", 1) == entry.get("attempt", 1):
            raise ValueError(f"BotGate 报告的 {name} 步骤重复")
        if not previous or entry.get("attempt", 1) > previous.get("attempt", 1):
            steps[name] = entry
    if not steps:
        raise ValueError("BotGate 报告没有可对比的检查步骤")
    return steps


def relative_text(value, roots):
    value = str(value or "")
    for root in roots:
        if root:
            prefix = str(root).rstrip("/\\")
            value = value.replace(prefix + "/", "").replace(prefix + "\\", "")
    return value


def findings(step, roots):
    rows = []
    name = step["name"]

    def append(kind, item, code, level, message):
        path = relative_text(str(item.get("file") or "").replace("\\", "/"), roots).removeprefix("./")
        rows.append({"step": name, "kind": kind, "code": code or name, "level": level or "warning",
                     "path": path, "line": item.get("line"), "column": item.get("column"),
                     "message": relative_text(message, roots)})

    for diagnostic in step.get("diagnostics") or []:
        append("diagnostic", diagnostic, diagnostic.get("code"), diagnostic.get("level"), diagnostic.get("message"))
    for case in step.get("testCases") or []:
        if case.get("status") == "failed":
            append("test", case, case.get("name"), "error", case.get("message") or "failed")
    if step.get("status") == "failed" and not rows and step.get("failureSummary"):
        append("step", {}, step.get("reasonCode"), "error", step["failureSummary"])
    return rows


def comparable_run(step, rows):
    if step is None or step.get("status") not in ("passed", "failed"):
        return False
    if step.get("failureClass") in ("timeout", "tool-missing", "infra-blocked", "network-failure", "flaky"):
        return False
    if step.get("status") == "passed":
        return True
    has_diagnostics = any(row["kind"] != "step" for row in rows)
    return bool(rows) and not step.get("missingTools") and (step.get("failureClass") == "code-failure" or has_diagnostics)


class StagedLocations:
    """Project old line numbers onto unchanged lines in the staged pre-merge."""

    def __init__(self, root, base_sha):
        self.root = root
        self.base_sha = base_sha
        self.changed = {}
        self.line_maps = {}
        data = self.diff("--name-status", "-z")
        fields = iter(data.split(b"\0")[:-1])
        for status in fields:
            old = os.fsdecode(next(fields))
            if status.startswith(b"R"):
                self.changed[old] = os.fsdecode(next(fields))
            elif status == b"D":
                self.changed[old] = None
            else:
                self.changed[old] = old

    def diff(self, *arguments, paths=()):
        return subprocess.check_output(["git", "--literal-pathspecs", "diff", "--cached", "--find-renames",
                                        "--no-ext-diff", "--no-textconv", *arguments, self.base_sha, "--", *paths],
                                       cwd=self.root)

    def line_map(self, old, new):
        if old in self.line_maps:
            return self.line_maps[old]
        raw = self.diff("--unified=0", "--no-color", paths=[old] if old == new else [old, new])
        starts, shifts = [], []
        shift = 0
        for match in re.finditer(rb"^@@ -(\d+)(?:,(\d+))? \+\d+(?:,(\d+))? @@", raw, re.M):
            start, before, after = int(match[1]), int(match[2] or b"1"), int(match[3] or b"1")
            if before:
                # These old lines were replaced or removed and have no corresponding new line.
                starts.append(start)
                shifts.append(None)
            # A pure insertion takes effect *after* the hunk's stated old line.
            starts.append(start + (before or 1))
            shift += after - before
            shifts.append(shift)
        self.line_maps[old] = starts, shifts
        return starts, shifts

    def project(self, path, line):
        if path not in self.changed:
            return path, line
        new = self.changed[path]
        if new is None or not line:
            return new, line
        starts, shifts = self.line_map(path, new)
        index = bisect_right(starts, line) - 1
        shift = shifts[index] if index >= 0 else 0
        return (None, line) if shift is None else (new, line + shift)


def key(row, path, line):
    return row["kind"], row["code"], row["level"], path, line, row["column"], row["message"]


def compare_reports(current, baseline, root, base_root, base_sha):
    """Compare matching completed steps. Missing/incompatible observations remain unclassified."""
    live, old = run_steps(current), run_steps(baseline)
    current_roots = (current.get("cwd"), root.as_posix())
    old_roots = (baseline.get("cwd"), base_root.as_posix())
    locations = StagedLocations(root, base_sha)
    out = {"status": "compared", "base_sha": base_sha, "added_findings": [], "existing_findings": [],
           "resolved_findings": [], "unclassified_findings": [], "uncompared_steps": []}
    compared_steps = 0
    for name in sorted(live.keys() | old.keys()):
        new_step, old_step = live.get(name), old.get(name)
        now = findings(new_step, current_roots) if new_step else []
        before = findings(old_step, old_roots) if old_step else []
        issue = (new_step or {}).get("comparisonUnavailable") or (old_step or {}).get("comparisonUnavailable")
        if issue:
            reason = issue
        elif new_step and old_step and new_step.get("status") == old_step.get("status") == "skipped":
            continue
        elif not (comparable_run(new_step, now) and comparable_run(old_step, before)):
            reason = "一侧缺少完整检查结果"
        elif (new_step.get("component") != old_step.get("component") or
              relative_text(new_step.get("command"), current_roots) != relative_text(old_step.get("command"), old_roots)):
            reason = "两次执行的检查命令不同"
        else:
            reason = None
        if reason:
            out["uncompared_steps"].append({"step": name, "reason": reason})
            out["unclassified_findings"].extend(now)
            continue

        compared_steps += 1
        remaining = defaultdict(deque)
        for row in before:
            path, line = locations.project(row["path"], row["line"])
            remaining[key(row, path, line)].append(row)
        for row in now:
            matches = remaining.get(key(row, row["path"], row["line"]))
            if matches:
                matches.popleft()
                out["existing_findings"].append(row)
            else:
                out["added_findings"].append(row)
        for rows in remaining.values():
            out["resolved_findings"].extend(rows)
    if out["uncompared_steps"]:
        out.update(status="partial", reason="部分检查的两次结果无法比较")
    if not compared_steps:
        out.update(status="unavailable", reason="没有取得两侧可对比的检查结果")
    return out
