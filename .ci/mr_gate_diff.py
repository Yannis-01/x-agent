"""Compare BotGate run diagnostics using their check, message and Git-mapped source location."""
from bisect import bisect_right
from collections import Counter, defaultdict, deque
import filecmp
import os
from pathlib import Path, PureWindowsPath
import re
import subprocess

from mr_gate_cargo import absence_observed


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


class CheckoutPaths:
    def __init__(self, *roots):
        absolute = {str(r).replace("\\", "/").rstrip("/") for r in roots if r and
                    (str(r).startswith("/") or PureWindowsPath(r).is_absolute())}
        self.prefixes = sorted(absolute - {""}, key=len, reverse=True)
        alternatives = [r"[/\\]".join(re.escape(p) for p in root.split("/")) for root in self.prefixes]
        # In diagnostic text and shell commands a path may start after an
        # opening quote or as an option value. A slash *inside* a path is
        # never such a boundary, even if its directory is named "workspace".
        self.token = re.compile(
            r"""(?<![^\s'"`(\[{<])(?P<option>[\w-]+=)?(?:%s)(?:(?P<slash>[/\\])|(?=$|[\s'"`)\]}>]))"""
            % "|".join(alternatives)) if alternatives else None

    def source(self, value):
        path = str(value or "").replace("\\", "/")
        for prefix in self.prefixes:
            if path.startswith(prefix + "/"):
                return path[len(prefix) + 1:]
        return path.removeprefix("./")

    def text(self, value):
        value = str(value or "")
        if not self.token:
            return value
        return self.token.sub(lambda m: (m["option"] or "") + ("" if m["slash"] else "."), value)


def findings(step, paths):
    rows = []
    name = step["name"]

    def append(kind, item, code, level, message):
        path = paths.source(item.get("file"))
        row = {"step": name, "kind": kind, "code": code or name, "level": level or "warning",
               "path": path, "line": item.get("line"), "column": item.get("column"),
               "message": paths.text(message)}
        if "cargoTargets" in item:
            row["cargoTargets"] = item["cargoTargets"]
        rows.append(row)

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


def reindented_lines(body, old_start, new_start, count):
    """Map only unique source lines in a block changed solely by leading ASCII spaces."""
    lines = body.split(b"\n")
    before = [s[1:] for s in lines if s.startswith(b"-")]
    after = [s[1:] for s in lines if s.startswith(b"+")]
    source = [s.lstrip(b" ") for s in before]
    if len(source) != count or source != [s.lstrip(b" ") for s in after]:
        return {}
    counts = Counter(source)
    return {old_start + i: (new_start + i, len(old) - len(code), len(new) - len(old))
            for i, (old, new, code) in enumerate(zip(before, after, source))
            if code and not code.startswith(b"\t") and counts[code] == 1}


def parse_patch(raw):
    starts, shifts, reindented = [], [], {}
    shift = 0
    hunks = list(re.finditer(rb"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@[^\n]*\n", raw, re.M))
    for i, match in enumerate(hunks):
        start, before = int(match[1]), int(match[2] or b"1")
        new_start, after = int(match[3]), int(match[4] or b"1")
        if before:
            starts.append(start)
            shifts.append(None)
            if before == after:
                end = hunks[i + 1].start() if i + 1 < len(hunks) else len(raw)
                reindented.update(reindented_lines(raw[match.end():end], start, new_start, before))
        # A pure insertion takes effect *after* the hunk's stated old line.
        starts.append(start + (before or 1))
        shift += after - before
        shifts.append(shift)
    return starts, shifts, reindented


def cargo_source(records):
    """Read only regular files from the recorded build-script OUT_DIRs for this package."""
    representative = None
    for directory, relative in records:
        root, path = Path(directory), Path(relative)
        if (not root.is_absolute() or root.name != "out" or "build" not in root.parts[:-1]
                or root.resolve(strict=True) != root or not path.parts or path.anchor or ".." in path.parts):
            return None
        physical = (root / path).resolve(strict=True)
        if not physical.is_relative_to(root) or not physical.is_file():
            return None
        if representative and not filecmp.cmp(physical, representative, shallow=False):
            # A single logical file can have different contents for different Cargo features.
            return None
        representative = physical
    return representative


def projected_line(mapping, path, line, column):
    if not line:
        return path, line, column
    starts, shifts, reindented = mapping
    if line in reindented:
        moved, indentation, delta = reindented[line]
        if column is None or column > indentation:
            return path, moved, None if column is None else column + delta
    index = bisect_right(starts, line) - 1
    shift = shifts[index] if index >= 0 else 0
    return (None, line, column) if shift is None else (path, line + shift, column)


class StagedLocations:
    """Project locations through the staged pre-merge and its generated source files."""

    def __init__(self, root, base_root, base_sha):
        self.root = root
        self.base_root = base_root
        self.base_sha = base_sha
        self.changed = {}
        self.line_maps = {}
        self.cargo_maps = {}
        self.tracked = None
        self.checked_sources = set()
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

    def generated_map(self, name):
        # Both checkouts regenerate the untracked SDK. Inspect only diagnosed
        # files, at most once per comparison, without walking Cargo's target tree.
        if self.root == self.base_root or name in self.checked_sources:
            return
        self.checked_sources.add(name)
        path = Path(name)
        if not path.parts or path.anchor or ".." in path.parts:
            return
        if self.tracked is None:
            listing = subprocess.check_output(["git", "ls-files", "--cached", "-z"], cwd=self.root)
            self.tracked = {os.fsdecode(p) for p in listing.split(b"\0") if p}
        if name in self.tracked:
            return
        old, new = (self.base_root / path).resolve(), (self.root / path).resolve()
        if not old.is_relative_to(self.base_root) or not new.is_relative_to(self.root):
            return
        if not old.is_file() or not new.is_file():
            return
        self.changed[name] = name
        self.line_maps[name] = self.file_patch(old, new)

    def file_patch(self, old, new):
        if filecmp.cmp(old, new, shallow=False):
            return ([], [], {})
        result = subprocess.run(["git", "diff", "--no-index", "--no-ext-diff", "--no-textconv",
                                 "--unified=0", "--no-color", "--", old, new], cwd=self.root, stdout=subprocess.PIPE)
        if result.returncode not in (0, 1):
            result.check_returncode()
        return parse_patch(result.stdout)

    def cargo_map(self, name, old_records, new_records):
        # The log reader supplies the allowed OUT_DIR for each physical variant.
        # A different step may have built the same logical path with other features.
        _, marker, tail = ("/" + name).partition("/$OUT_DIR/")
        if not marker or not old_records or not new_records:
            return None
        old, new = [tuple(sorted((r["root"], r["path"]) for r in records)) for records in (old_records, new_records)]
        if any(path != tail for _, path in (*old, *new)):
            return None
        if (old, new) not in self.cargo_maps:
            mapping = None
            try:
                left, right = cargo_source(old), cargo_source(new)
                if left and right:
                    mapping = self.file_patch(left, right)
            except (OSError, RuntimeError, subprocess.CalledProcessError):
                pass  # A missing or unreadable build output cannot establish a location.
            self.cargo_maps[old, new] = mapping
        return self.cargo_maps[old, new]

    def project(self, path, line, column):
        if path not in self.changed and path and line:
            self.generated_map(path)
        if path not in self.changed:
            return path, line, column
        new = self.changed[path]
        if new is None or not line:
            return new, line, column
        if path not in self.line_maps:
            raw = self.diff("--unified=0", "--no-color", paths=[path] if path == new else [path, new])
            self.line_maps[path] = parse_patch(raw)
        return projected_line(self.line_maps[path], new, line, column)


def key(row, path, line, column):
    return row["kind"], row["code"], row["level"], path, line, column, row["message"]


def compare_reports(current, baseline, root, base_root, base_sha):
    """Compare matching completed steps. Missing/incompatible observations remain unclassified."""
    live, old = run_steps(current), run_steps(baseline)
    current_paths = CheckoutPaths(current.get("cwd"), root)
    old_paths = CheckoutPaths(baseline.get("cwd"), base_root)
    locations = StagedLocations(root, base_root, base_sha)
    out = {"status": "compared", "base_sha": base_sha, "added_findings": [], "existing_findings": [],
           "resolved_findings": [], "unclassified_findings": [], "uncompared_steps": []}
    compared_steps = 0
    for name in sorted(live.keys() | old.keys()):
        new_step, old_step = live.get(name), old.get(name)
        now = findings(new_step, current_paths) if new_step else []
        before = findings(old_step, old_paths) if old_step else []
        issue = (new_step or {}).get("comparisonUnavailable") or (old_step or {}).get("comparisonUnavailable")
        if issue:
            reason = issue
        elif new_step and old_step and new_step.get("status") == old_step.get("status") == "skipped":
            continue
        elif not (comparable_run(new_step, now) and comparable_run(old_step, before)):
            reason = "一侧缺少完整检查结果"
        elif (new_step.get("component") != old_step.get("component") or
              current_paths.text(new_step.get("cargoWorkspaceCommand", new_step.get("command"))) !=
              old_paths.text(old_step.get("cargoWorkspaceCommand", old_step.get("command")))):
            reason = "两次执行的检查命令不同"
        else:
            reason = None
        if reason:
            out["uncompared_steps"].append({"step": name, "reason": reason})
            out["unclassified_findings"].extend(now)
            continue

        compared_steps += 1
        old_outputs = old_step.get("cargoGeneratedFiles", {})
        new_outputs = new_step.get("cargoGeneratedFiles", {})
        shared = {r["path"] for r in now} & {r["path"] for r in before}
        maps = {path: locations.cargo_map(path, old_outputs.get(path, []), new_outputs.get(path, []))
                for path in shared & (old_outputs.keys() | new_outputs.keys())}
        uncertain_outputs = {path for path, mapping in maps.items() if mapping is None}
        remaining = defaultdict(deque)
        for row in before:
            path = row["path"]
            if path in uncertain_outputs:
                continue
            if path in maps:
                location = projected_line(maps[path], path, row["line"], row["column"])
            elif path in old_outputs:
                location = (path, row["line"], row["column"])
            else:
                location = locations.project(path, row["line"], row["column"])
            remaining[key(row, *location)].append(row)
        unknown_now = unknown_old = 0
        for row in now:
            if row["path"] in uncertain_outputs:
                out["unclassified_findings"].append(row)
                continue
            matches = remaining.get(key(row, row["path"], row["line"], row["column"]))
            if matches:
                matches.popleft()
                out["existing_findings"].append(row)
            elif absence_observed(row, old_step):
                out["added_findings"].append(row)
            else:
                unknown_now += 1
                out["unclassified_findings"].append(row)
        for rows in remaining.values():
            for row in rows:
                if absence_observed(row, new_step):
                    out["resolved_findings"].append(row)
                else:
                    unknown_old += 1
        if unknown_now or unknown_old or uncertain_outputs:
            gaps = []
            if uncertain_outputs:
                current_count = sum(r["path"] in uncertain_outputs for r in now)
                base_count = sum(r["path"] in uncertain_outputs for r in before)
                gaps.append(f"{len(uncertain_outputs)} 个 Cargo 生成文件无法读取或存在不同内容的构建变体，"
                            f"{current_count} 条本次命中、{base_count} 条基线命中无法确认归属")
            if unknown_now:
                gaps.append(f"基线未完整检查对应目标，{unknown_now} 条本次命中无法确认是否新增")
            if unknown_old:
                gaps.append(f"本次未完整检查对应目标，{unknown_old} 条基线命中无法确认是否已解决")
            out["uncompared_steps"].append({"step": name, "reason": "；".join(gaps)})
    if out["uncompared_steps"]:
        out.update(status="partial", reason="部分检查的两次结果无法比较")
    if not compared_steps:
        out.update(status="unavailable", reason="没有取得两侧可对比的检查结果")
    for group in ("added_findings", "existing_findings", "resolved_findings", "unclassified_findings"):
        for row in out[group]:
            row.pop("cargoTargets", None)
    return out
