"""Render the MR quality rows and folded evidence consumed by the Jenkins PR reporter."""
import argparse
from collections import defaultdict
from dataclasses import dataclass, field
import html
import json
import math
import os
from pathlib import Path
import re
import subprocess
import sys

from mr_gate_cargo import detailed_diagnostics


METRICS = {
    "size.nbnc_lines": "代码行数 (NBNC)",
    "file.lines.average": "平均文件行数",
    "function.lines.average": "平均函数行数",
    "complexity.cyclomatic.average": "平均圈复杂度",
    "duplication.code_ratio": "代码重复率",
    "duplication.file_exact_ratio": "文件重复率",
    "safety.unsafe_density": "Unsafe 密度",
    "rules.conformity.total": "规则遵从度",
}
GATE_NAMES = {"check": "Cargo Check", "clippy": "Clippy", "doc-check": "文档检查", "fmt": "Rustfmt"}
FINDINGS = ("added_findings", "existing_findings", "resolved_findings")
CARGO_STEPS = ("check", "clippy", "doc-check")
CARGO_CHECKS = tuple(GATE_NAMES[step] for step in CARGO_STEPS)


def load_object(path):
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}
    return data if isinstance(data, dict) else {}


def text(value, limit=300):
    """Keep source-controlled diagnostics inside their Markdown cell or disclosure."""
    value = " ".join(str(value or "").split())
    if len(value) > limit:
        value = value[:limit] + "…"
    escaped = html.escape(value, quote=False).replace("|", "&#124;")
    return re.sub(r"([\\`\[\]*_!~])", r"\\\1", escaped)


def valid_base(comparison):
    sha = comparison.get("base_sha")
    return isinstance(sha, str) and re.fullmatch("[a-fA-F0-9]{40}", sha)


def records(items):
    return isinstance(items, list) and all(isinstance(item, dict) for item in items)


def comparison_error(comp, gate=False):
    reason = comp.get("reason") or "缺少有效的基线比较报告。"
    if not valid_base(comp) or comp.get("status") not in (("compared", "partial") if gate else ("compared",)):
        return reason
    fields = list(FINDINGS)
    if gate:
        fields.extend(key for key in ("unclassified_findings", "uncompared_steps") if key in comp)
        if comp["status"] == "partial" and not comp.get("uncompared_steps"):
            return reason
    elif not isinstance(comp.get("metric_deltas"), dict):
        return reason
    for key in fields:
        items = comp.get(key)
        if not records(items) or (gate and any(not isinstance(item.get("step"), str) or not item["step"]
                                               for item in items)):
            return reason
    return ""


@dataclass
class Check:
    name: str
    scope: str
    duration: str = "—"
    added: list = field(default_factory=list)
    stock: list = field(default_factory=list)
    fixed: list = field(default_factory=list)
    unknown: list = field(default_factory=list)
    reason: str = ""
    skipped: bool = False

    def row(self, *, added_only=False):
        if self.reason:
            state = f"🔴 已确认 {len(self.added)}（部分未比较）" if self.added else "🔴 未能比较"
            stock = f"≥{len(self.stock)}" if self.stock else "—"
        elif self.skipped:
            state, stock = "⏭ 跳过", "—"
        else:
            state = f"🔴 新增 {len(self.added)} 条{issue_type(self.added)}" if self.added else "🟢 无新增"
            stock = str(len(self.stock))
        if added_only:
            stock = "—"
            if not self.reason and not self.skipped and self.added and issue_type(self.added) == "警告":
                state = f"🟢 通过（新增 {len(self.added)} 条警告）"
        return f"| {text(self.name, 80)} | {text(self.scope, 100)} | {state} | {stock} | {self.duration} |"


def issue_type(findings):
    levels = {item.get("level") or item.get("severity") for item in findings}
    if levels == {"warning"}:
        return "警告"
    if levels == {"error"}:
        return "错误"
    return "问题"


def package_scope(directory, packages, base):
    scope = f"检查 {len(packages)} 个包（含改动包及依赖它们的包）"
    if not packages or not re.fullmatch(r"[0-9a-fA-F]{40}", base or ""):
        return scope
    # Use the same staged pre-merge and Cargo package roots as the scope selector.
    metadata = load_object(directory / "cache/cargo-workspace-metadata.json").get("metadata")
    if not isinstance(metadata, dict) or not metadata.get("workspace_root"):
        return scope
    root = Path(metadata["workspace_root"])
    members = set(metadata.get("workspace_members") or [])
    roots = {}
    for package in metadata.get("packages") or []:
        if package.get("id") in members and package.get("name") in packages:
            manifest = Path(package.get("manifest_path") or "")
            if manifest.is_relative_to(root):
                roots[manifest.parent.relative_to(root)] = package["name"]
    if set(roots.values()) != set(packages):
        return scope
    changes = subprocess.run(["git", "diff", "--cached", "--no-renames", "--name-only", "-z", base, "--"],
                             capture_output=True)
    if changes.returncode or not changes.stdout:
        return scope
    direct = set()
    for path in changes.stdout.rstrip(b"\0").split(b"\0"):
        owner = next((roots[d] for d in Path(os.fsdecode(path)).parents if d in roots), None)
        if owner is None:
            return scope
        direct.add(owner)
    return f"检查 {len(packages)} 个包（本次改动 {len(direct)} 个，依赖它们的 {len(packages) - len(direct)} 个）"


def diagnostic_key(item):
    return (item.get("path") or item.get("file"), item.get("line"), item.get("column"),
            item.get("code"), item.get("level"), item.get("message"))


def gate_checks(report, scope, comp, warning, directory, expected_base):
    reason = warning or comparison_error(comp, gate=True)
    steps = report.get("steps")
    if not records(steps):
        return [Check("BotGate", "静态与规范检查", reason=warning or "缺少有效的 report.json，未取得本次检查结果。")]

    latest = {}
    for step in steps:
        if step.get("phase") != "run" or step.get("component") == "metric":
            continue
        name = step.get("name") or step.get("component")
        if not isinstance(name, str) or not name:
            return [Check("BotGate", "静态与规范检查", reason="报告中的检查名称无效。")]
        previous = latest.get(name)
        attempt = step.get("attempt", 1)
        if not isinstance(attempt, int) or (previous and attempt == previous.get("attempt", 1)):
            return [Check("BotGate", "静态与规范检查", reason=f"{name} 的执行次数记录无效。")]
        if not previous or attempt > previous.get("attempt", 1):
            latest[name] = step

    groups = defaultdict(lambda: defaultdict(list))
    if not reason:
        for field_name in (*FINDINGS, "unclassified_findings", "uncompared_steps"):
            for item in comp.get(field_name, []):
                groups[item["step"]][field_name].append(item)
    checks = []
    packages = scope.get("packages")
    selected = (package_scope(directory, packages, expected_base)
                if scope.get("mode") == "packages" and isinstance(packages, list) else "改动包及反向依赖")
    for name in dict.fromkeys([*latest, *groups]):
        step = latest.get(name, {})
        group = groups[name]
        label = GATE_NAMES.get(name, name)
        description = "BotGate"
        if name in CARGO_STEPS and scope.get("mode") == "packages":
            description = selected
        elif scope.get("mode") == "workspace" and name in GATE_NAMES:
            description = "全仓"
        ms = step.get("durationMs")
        duration = f"{round(ms / 1000)}s" if isinstance(ms, (int, float)) and math.isfinite(ms) and ms >= 0 else "—"
        check = Check(label, description, duration, group["added_findings"], group["existing_findings"],
                      group["resolved_findings"], group["unclassified_findings"])
        incomplete = group["uncompared_steps"]
        check.reason = reason or " ".join(str(item.get("reason") or "检查未完成。") for item in incomplete)
        if not check.reason and (check.unknown or step.get("status") not in ("passed", "failed", "skipped")):
            check.reason = "缺少完整检查结果。"
        check.skipped = step.get("status") == "skipped"
        if name in CARGO_STEPS and step.get("rawLog") and (check.added or check.stock):
            root = Path(report.get("cwd") or Path.cwd())
            raw = detailed_diagnostics(step.copy(), directory, root)
            rendered = {diagnostic_key(d): d["rendered"] for d in raw or [] if d.get("rendered")}
            for item in (*check.added, *check.stock):
                original = rendered.get(diagnostic_key(item))
                if original:
                    item["rendered"] = original
        if check.reason and not check.unknown:
            diagnostics = step.get("diagnostics")
            if records(diagnostics):
                check.unknown = diagnostics
            if not check.unknown and step.get("failureSummary"):
                check.unknown = [{"message": step["failureSummary"]}]
        checks.append(check)
    return checks or [Check("BotGate", "静态与规范检查", reason=reason or "报告中缺少已执行的检查步骤。")]


def metric_check(metric, comp):
    check = Check("BotMetric", "全仓度量")
    check.reason = comparison_error(comp)
    if not check.reason and (not records(metric.get("metrics")) or metric.get("status", "complete") != "complete"):
        check.reason = "缺少完整的 metric.json。"
    if check.reason:
        if records(metric.get("findings")):
            check.unknown = metric["findings"]
    else:
        check.added, check.stock, check.fixed = (comp[key] for key in FINDINGS)
    check.scope = duplication_summary(metric, check)
    return check


def duplication_summary(metric, check):
    ids = ("duplication.code_ratio", "duplication.file_exact_ratio")
    metrics, limits = metric.get("metrics"), metric.get("quality_targets")
    entries = {m["id"]: m for m in metrics if m.get("id") in ids} if records(metrics) else {}
    targets = {t["metric_id"]: t for t in limits if t.get("metric_id") in ids
               and t.get("operator") == "max"} if records(limits) else {}
    parts = []
    for key in ids:
        entry, target = entries.get(key, {}), targets.get(key, {})
        value = entry.get("value")
        actual = "—"
        if (entry.get("unit") == "ratio" and entry.get("status", "available") == "available"
                and type(value) in (int, float) and 0 <= value <= 1):
            actual = f"{value:.2%}"
        threshold = target.get("target")
        limit = value_text(threshold, "ratio") if type(threshold) in (int, float) and 0 <= threshold <= 1 else "—"
        item = f"{METRICS[key]} {actual} / 上限 {limit}"
        if actual != "—" and limit != "—" and target.get("status") == "exceeded":
            subject = f"quality-target:{target.get('id')}"
            label = "超限"
            for findings, source in ((check.added, "新增超限"), (check.stock, "存量超限")):
                if any(f.get("stable_subject") == subject for f in findings):
                    label = source
                    break
            item += f"（{label}）"
        parts.append(item)
    return "全仓度量 · " + "；".join(parts)


def finding_line(name, item):
    loc = item.get("location")
    line = item.get("line") or (loc.get("start_line") if isinstance(loc, dict) else None)
    path = str(item.get("path") or item.get("file") or "").replace("\\", "/").removeprefix(Path.cwd().as_posix() + "/")
    place = text(f"{path}:{line}" if path and line else path, 200)
    rule = text(item.get("code") or item.get("rule_id"), 100)
    message = text(item.get("message") or item.get("human_message") or item.get("stable_subject"))
    return "- " + " · ".join(v for v in (text(name, 80), place, rule, message) if v)


def finding_lines(items, *, names=False):
    for check, findings in items:
        for finding in findings:
            yield finding_line(check.name if names else "", finding)


def collect_evidence(checks, field_name):
    evidence = {}
    for check in checks:
        for item in getattr(check, field_name):
            # Only the three Cargo tools share rustc diagnostics. A rule without
            # a precise source location is not evidence of the same occurrence.
            key = diagnostic_key(item)
            same_source = (check.name in CARGO_CHECKS and item.get("kind") == "diagnostic"
                           and key[0] and key[1] and key[2])
            identity = key if same_source else len(evidence)
            if identity not in evidence:
                evidence[identity] = (item, [])
            previous, names = evidence[identity]
            if check.name not in names:
                names.append(check.name)
            if item.get("rendered") and not previous.get("rendered"):
                evidence[identity] = (item, names)
    return list(evidence.values())


def raw_evidence(entries):
    # rustc can underline multiple primary spans in one rendered message.
    # Count each confirmed location, but print that source excerpt only once.
    excerpts = defaultdict(list)
    for item, names in entries:
        loc = item.get("location") or {}
        place = ":".join(str(v) for v in (item.get("path") or item.get("file"),
                                          item.get("line") or loc.get("start_line"),
                                          item.get("column") or loc.get("start_column")) if v)
        if item.get("rendered"):
            key = (item["rendered"], tuple(names))
        else:
            key = len(excerpts)
        excerpts[key].append((item, names, place))
    for group in excerpts.values():
        item, names, _ = group[0]
        rule = item.get("code") or item.get("rule_id")
        label = " · ".join(filter(None, (text(rule, 100), "、".join(text(n, 80) for n in names))))
        if len(group) > 1:
            label += f" · {len(group)} 个位置"
        places = "、".join(place for _, _, place in group if place)
        if places:
            label += " · " + text(places, 500)
        original = (item.get("rendered") or item.get("message") or item.get("evidence")
                    or json.dumps(item, ensure_ascii=False))
        # Escape only for HTML display. Keep tool output, spacing, source and help together.
        yield f"{label}\n\n<pre>{html.escape(str(original).rstrip(), quote=False)}</pre>\n", label


def fit_evidence(evidence, budget):
    # Reserve space for locations first so a long excerpt cannot hide a later finding.
    candidates = []
    for entry in evidence:
        if isinstance(entry, tuple):
            full, label = entry
            compact = label + " · 原文见归档"
            if len(full) < len(compact):
                compact = full
        else:
            compact = full = entry
        candidates.append((compact, full))
    locator_budget = budget
    if sum(len(compact) + 1 for compact, _ in candidates) > budget and any(a != b for a, b in candidates):
        locator_budget //= 2  # Even a very large stock list should show some complete diagnostics.
    preview, omitted = [], False
    for compact, full in candidates:
        cost = len(compact) + 1
        if cost > locator_budget:
            omitted = True
            continue
        preview.append((compact, full))
        locator_budget -= cost
        budget -= cost
    for compact, full in preview:
        if len(full) - len(compact) <= budget:
            budget -= len(full) - len(compact)
            yield full
        else:
            omitted = True
            yield compact
    if omitted:
        yield "完整明细见归档检查报告。"


def value_text(value, unit, delta=False):
    if not isinstance(value, (int, float)) or not math.isfinite(value):
        return "—"
    suffix = ""
    if unit == "ratio":
        value *= 100
        suffix = " 个百分点" if delta else "%"
    return f"{'+' if delta and value > 0 else ''}{value:,.6g}{suffix}"


def metric_changes(metric, comp):
    deltas = comp.get("metric_deltas") or {}
    entries = metric.get("metrics")
    entries = {m.get("id"): m for m in entries if isinstance(m.get("id"), str)} if records(entries) else {}
    for key in sorted(deltas):
        if deltas[key]:
            entry = entries.get(key, {})
            change = value_text(deltas[key], entry.get("unit"), True)
            current = value_text(entry.get("value"), entry.get("unit"))
            yield f"- {text(METRICS.get(key, key), 90)} · 当前 {current} · 相对基线 {change}"


def incomplete_details(check, *, added_only=False):
    yield text(check.reason)
    if check.unknown:
        yield f"本次扫描有 {len(check.unknown)} 项待分类。"
        if not added_only:
            yield from finding_lines([(check, check.unknown)])


def wiki_stock(checks):
    """Group repeated diagnostics without dropping locations or limiting the Wiki to the PR comment budget."""
    parts = []
    for check in checks:
        if not check.stock:
            continue
        groups = defaultdict(lambda: defaultdict(list))
        for row in check.stock:
            loc = row.get("location") or {}
            path = row.get("path") or row.get("file") or "项目级"
            path = str(path).removeprefix(Path.cwd().as_posix() + "/")
            rule = row.get("code") or row.get("rule_id") or ""
            msg = row.get("message") or row.get("human_message") or row.get("stable_subject") or ""
            line = row.get("line") or loc.get("start_line")
            end = loc.get("end_line")
            column = row.get("column") or loc.get("start_column")
            position = str(line or "")
            if line and end and line != end:
                position += f"-{end}"
            elif line and column:
                position += f":{column}"
            groups[(str(rule), str(msg))][path].append(position)
        title = "BotMetric" if check.name == "BotMetric" else f"BotGate · {check.name}"
        parts.extend(["<details>", f"<summary>{html.escape(title)} · {len(check.stock)} 项存量问题</summary>", ""])
        for (rule, msg), paths in sorted(groups.items()):
            parts.append(f"- {text(rule, len(rule))} {text(msg, len(msg))}".rstrip())
            for path, positions in sorted(paths.items()):
                where = ", ".join(filter(None, positions))
                if not where and len(positions) > 1:
                    where = f"{len(positions)} 处"
                parts.append(f"  - {text(path, len(path))}" + (f"（{text(where, len(where))}）" if where else ""))
        parts.extend(["", "</details>", ""])
    return "\n".join(parts)


def render(directory, gate_rc, gate_duration, warning="", wiki_path=None, expected_base=None,
           *, metric_directory=None, expand_added=False, added_only=False):
    gates = load_object(directory / "gate-comparison.json")
    metric_directory = metric_directory or directory
    metric = load_object(metric_directory / "metric.json")
    metrics = load_object(metric_directory / "metric-comparison.json")
    if valid_base(gates) and valid_base(metrics) and gates["base_sha"] != metrics["base_sha"]:
        gates = metrics = {"status": "unavailable", "reason": "BotGate 和 BotMetric 的比较基线不一致。"}
    if expected_base:
        mismatch = {"status": "unavailable", "reason": "比较报告的基线与本次预合并使用的目标提交不一致。"}
        if valid_base(gates) and gates["base_sha"] != expected_base:
            gates = mismatch
        if valid_base(metrics) and metrics["base_sha"] != expected_base:
            metrics = mismatch
    # The Jenkins action also returns 2 for a comparison failure. Keep verified
    # findings and the specific comparison reason when the scanner wrote them.
    comparison_failure = added_only and gates.get("status") in ("partial", "unavailable")
    if gate_rc not in (0, 1, None) and not warning and not comparison_failure:
        warning = f"BotGate 异常退出（退出码 {gate_rc}）。"
    checks = gate_checks(load_object(directory / "report.json"), load_object(directory / "gate-scope.json"),
                         gates, warning, directory, expected_base)
    measurement = metric_check(metric, metrics)
    if added_only:
        measurement.scope = "全仓度量 · 仅检查新增"
    checks = [c for name in CARGO_CHECKS for c in checks if c.name == name] + [measurement] + [
        c for c in checks if c.name not in CARGO_CHECKS
    ]
    if wiki_path is not None and not added_only:
        confirmed = [c for c in checks if expected_base and
                     (metrics if c is measurement else gates).get("base_sha") == expected_base]
        try:
            stock = wiki_stock(confirmed)
            temporary = wiki_path.with_suffix(".tmp")
            temporary.write_text(f"本次构建基线 `{expected_base}`\n\n{stock}\n" if stock else "", encoding="utf-8")
            temporary.replace(wiki_path)
        except (OSError, ValueError, TypeError, AttributeError) as exc:
            print(f"Wiki 存量明细生成失败：{exc}", file=sys.stderr)
    duration = f" gate_dur={gate_duration}" if gate_duration is not None else ""
    header = f"<!-- CI_REPORT_V2: summary_owns_counts=1 review_table=1{duration} -->"
    rows = []
    blocks = []
    row_budget = 9000
    for index, check in enumerate(checks):
        row = check.row(added_only=added_only)
        row_budget -= len(row) + 1
        if row_budget < 0:
            rest = len(checks) - index
            rows.append(f"| 其他检查 | {rest} 项，见归档报告 | 🔴 详见报告 | — | — |")
            break
        rows.append(row)
        label = text(check.name, 80)
        if check.reason:
            blocks.append((f"{label} · 未完整比较", incomplete_details(check, added_only=added_only), False))
    added = collect_evidence(checks, "added")
    if added:
        title = f"本次新增 · 去重后 {len(added)} 条{issue_type([item for item, _ in added])}"
        blocks.insert(0, (title, raw_evidence(added), expand_added))
    if not added_only:
        stock = collect_evidence(checks, "stock")
        if stock:
            blocks.append((f"查看存量问题（各检查项合计 {sum(len(c.stock) for c in checks)} 条）",
                           raw_evidence(stock), False))
        fixed = [(check, check.fixed) for check in checks if check.fixed]
        if fixed:
            blocks.append((f"已解决的问题（{sum(len(f) for _, f in fixed)} 项）", finding_lines(fixed, names=True), False))
        if not measurement.reason and any(metrics["metric_deltas"].values()):
            blocks.append(("全仓指标变化", metric_changes(metric, metrics), False))

    # Each disclosure keeps its closing tag and a pointer to the full report.
    # Share the space across checks so a noisy tool cannot displace other groups.
    result = [header, "", *rows]
    if blocks:
        markup = sum(len(title) + 120 for title, _, _ in blocks)
        budget = max(0, 43000 - sum(map(len, result)) - markup)
        for index, (title, evidence, opened) in enumerate(blocks):
            result.extend(["", "<details open>" if opened else "<details>", f"<summary>{title}</summary>", ""])
            reserve = (len(blocks) - index - 1) * 2000
            remaining = max(0, budget - reserve) if index == 0 and added else budget // (len(blocks) - index)
            for line in fit_evidence(evidence, remaining):
                result.append(line)
                budget -= len(line) + 1
            result.extend(["", "</details>"])
    return "\n".join(result)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("gate_rc")
    parser.add_argument("duration")
    parser.add_argument("warning")
    parser.add_argument("wiki_body", type=Path, nargs="?")
    parser.add_argument("expected_base", nargs="?")
    parser.add_argument("--metric-dir", type=Path)
    parser.add_argument("--expand-added", action="store_true")
    parser.add_argument("--added-only", action="store_true", help="Show new findings and comparison failures only")
    args = parser.parse_args()
    if args.added_only:
        args.expected_base = args.expected_base or os.environ.get("CI_PINNED_BASE_SHA")
        if not args.expected_base:
            parser.error("--added-only requires a pinned base commit")
    print(render(args.directory, int(args.gate_rc) if args.gate_rc else None,
                 int(args.duration) if args.duration else None, args.warning, args.wiki_body,
                 args.expected_base, metric_directory=args.metric_dir, expand_added=args.expand_added,
                 added_only=args.added_only))
