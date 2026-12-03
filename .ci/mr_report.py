"""Render the MR quality rows and folded evidence consumed by the Jenkins PR reporter."""
from collections import defaultdict
from dataclasses import dataclass, field
import html
import json
import math
from pathlib import Path
import re
import sys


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

    def row(self):
        if self.reason:
            state = f"🔴 已确认 {len(self.added)}（部分未比较）" if self.added else "🔴 未能比较"
            stock = f"≥{len(self.stock)}" if self.stock else "—"
        elif self.skipped:
            state, stock = "⏭ 跳过", "—"
        else:
            state = f"{'🔴' if self.added else '🟢'} {len(self.added)}"
            stock = str(len(self.stock))
        return f"| {text(self.name, 80)} | {text(self.scope, 100)} | {state} | {stock} | {self.duration} |"


def gate_checks(report, scope, comp, warning):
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
    for name in dict.fromkeys([*latest, *groups]):
        step = latest.get(name, {})
        group = groups[name]
        label = GATE_NAMES.get(name, name)
        description = "BotGate"
        if name in ("check", "clippy", "doc-check") and scope.get("mode") == "packages":
            packages = scope.get("packages")
            description = f"改动包及反向依赖（{len(packages)} 个包）" if isinstance(packages, list) else "改动包及反向依赖"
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
    return check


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


def incomplete_details(check):
    yield text(check.reason)
    if check.unknown:
        yield f"本次扫描有 {len(check.unknown)} 项待分类。"
        yield from finding_lines([(check, check.unknown)])


def render(directory, gate_rc, gate_duration, warning=""):
    gates = load_object(directory / "gate-comparison.json")
    metric = load_object(directory / "metric.json")
    metrics = load_object(directory / "metric-comparison.json")
    if valid_base(gates) and valid_base(metrics) and gates["base_sha"] != metrics["base_sha"]:
        gates = metrics = {"status": "unavailable", "reason": "BotGate 和 BotMetric 的比较基线不一致。"}
    if gate_rc not in (0, 1, None) and not warning:
        warning = f"BotGate 异常退出（退出码 {gate_rc}）。"
    checks = gate_checks(load_object(directory / "report.json"), load_object(directory / "gate-scope.json"),
                         gates, warning)
    measurement = metric_check(metric, metrics)
    first = ("Cargo Check", "Clippy", "文档检查")
    checks = [c for name in first for c in checks if c.name == name] + [measurement] + [
        c for c in checks if c.name not in first
    ]
    duration = f" gate_dur={gate_duration}" if gate_duration is not None else ""
    header = f"<!-- CI_REPORT_V2: summary_owns_counts=1 review_table=1{duration} -->"
    rows = []
    blocks = []
    row_budget = 9000
    for index, check in enumerate(checks):
        row = check.row()
        row_budget -= len(row) + 1
        if row_budget < 0:
            rest = len(checks) - index
            rows.append(f"| 其他检查 | {rest} 项，见归档报告 | 🔴 详见报告 | — | — |")
            break
        rows.append(row)
        label = text(check.name, 80)
        if check.added:
            blocks.append((f"{label} · {len(check.added)} 条新增问题", finding_lines([(check, check.added)])))
        if check.reason:
            blocks.append((f"{label} · 未完整比较", incomplete_details(check)))
    for field_name, title in (("stock", "查看存量问题"), ("fixed", "已解决的问题")):
        items = [(check, getattr(check, field_name)) for check in checks if getattr(check, field_name)]
        count = sum(len(findings) for _, findings in items)
        if count:
            blocks.append((f"{title}（{count} 项）", finding_lines(items, names=True)))
    if not measurement.reason and any(metrics["metric_deltas"].values()):
        blocks.append(("全仓指标变化", metric_changes(metric, metrics)))

    # Each disclosure keeps its closing tag and a pointer to the full report.
    # Share the space across checks so a noisy tool cannot displace other groups.
    result = [header, "", *rows]
    if blocks:
        markup = sum(len(title) + 115 for title, _ in blocks)
        budget = max(0, min(6500, (43000 - sum(map(len, result)) - markup) // len(blocks)))
        for title, evidence in blocks:
            result.extend(["", "<details>", f"<summary>{title}</summary>", ""])
            remaining = budget
            for line in evidence:
                remaining -= len(line) + 1
                if remaining < 0:
                    result.append("完整明细见归档检查报告。")
                    break
                result.append(line)
            result.extend(["", "</details>"])
    return "\n".join(result)


if __name__ == "__main__":
    print(render(Path(sys.argv[1]), int(sys.argv[2]) if sys.argv[2] else None,
                 int(sys.argv[3]) if sys.argv[3] else None, sys.argv[4]))
