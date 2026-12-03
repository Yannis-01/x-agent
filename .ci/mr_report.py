"""Render MR quality findings from the actual Gate run and full-workspace Metric comparison."""
from collections import Counter
import html
import json
import math
import os
from pathlib import Path
import re
import subprocess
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


def load_object(path):
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}
    return data if isinstance(data, dict) else {}


def text(value, limit=300):
    """Keep source-controlled tool output inside its own Markdown line or table cell."""
    value = " ".join(str(value or "").split())
    if len(value) > limit:
        value = value[:limit] + "…"
    return re.sub(r"([\\`\[\]*_|!~])", r"\\\1", html.escape(value, quote=False))


def bounded(rows, budget, artifact):
    # Leave room for all sections, including the closing details tag, in the PR comment.
    result = []
    for i, row in enumerate(rows):
        budget -= len(row) + 1
        if budget < 0:
            result.append(f"另有 {len(rows) - i} 项，见 `{artifact}`。")
            break
        result.append(row)
    return result


def staged_files():
    diff = subprocess.run(["git", "diff", "--cached", "--no-renames", "--name-only", "-z", "HEAD", "--"],
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, check=False)
    return {os.fsdecode(name) for name in diff.stdout.split(b"\0") if name} if diff.returncode == 0 else set()


def location(path, line=None):
    path = str(path or "").replace("\\", "/").removeprefix(Path.cwd().as_posix() + "/")
    return path, text(f"{path}:{line}" if path and line else path, 200)


def gate_finding_rows(findings):
    rows = []
    for finding in findings:
        _, loc = location(finding.get("path"), finding.get("line"))
        step = text(finding.get("step"), 100)
        code = text(finding.get("code"), 100)
        rows.append(f"- **{step}** {code} {loc} · {text(finding.get('message'))}")
    return rows


def gate_section(report, scope, gate_rc, changed, warning="", comparison=None):
    comparison = comparison or {}
    lines = ["### BotGate 静态与规范检查", ""]
    if warning:
        lines.extend([f"⚠️ {warning}", ""])
    if scope.get("mode") == "packages":
        names = scope.get("packages", [])
        lines.extend([f"检查改动包及其反向依赖，共 {len(names)} 个包。{text('、'.join(names), 400)}", ""])
    elif scope.get("mode") == "workspace":
        lines.extend([f"本次执行全仓检查。{text(scope.get('reason'))}", ""])
    if not isinstance(report.get("steps"), list):
        rc = f"（BotGate 退出码 `{gate_rc}`）" if gate_rc is not None else ""
        reason = text(comparison.get("reason"))
        return lines + [f"⚠️ 缺少有效的 `report.json`{rc}，本次 BotGate 未比较。{reason}"]

    base = comparison.get("base_sha")
    valid_base = isinstance(base, str) and re.fullmatch("[a-fA-F0-9]{40}", base)
    comparable = (comparison.get("status") in ("compared", "partial") and valid_base
                  and all(isinstance(comparison.get(key), list)
                          for key in ("added_findings", "existing_findings", "resolved_findings")))
    counts = Counter(finding["step"] for key in ("added_findings", "existing_findings", "unclassified_findings")
                     for finding in comparison.get(key, [])) if comparable else Counter()
    incomplete = {item["step"] for item in comparison.get("uncompared_steps", [])} if comparable else set()
    steps, diagnostics = [], []
    for step in report["steps"]:
        if step.get("phase") != "run" or step.get("component") == "metric":
            continue
        step_name = step.get("name") or step.get("component")
        name = text(step_name, 100)
        status = step.get("status")
        issues = [(d.get("file"), d.get("line"), d.get("code") or name, d.get("message"))
                  for d in step.get("diagnostics") or []]
        issues.extend((tc.get("file"), None, tc.get("name"), tc.get("message") or tc.get("status"))
                      for tc in step.get("testCases") or [] if tc.get("status") not in ("passed", "skipped"))
        if status not in ("passed", "skipped") and not issues:
            issues.append((None, None, step.get("reasonCode") or name,
                           step.get("failureSummary") or step.get("stderrPreview") or step.get("why") or status))
        for file, line, code, message in issues:
            path, loc = location(file, line)
            tag = "（变更文件）" if path in changed else ""
            diagnostics.append((path not in changed, f"- **{name}** {text(code, 100)} · {loc}{tag} {text(message)}"))
        state = {"passed": "✅ 通过", "skipped": "⏭️ 跳过"}.get(status, text(status))
        seconds = round((step.get("durationMs") or 0) / 1000)
        count = counts[step_name] if comparable and (step_name in counts or step_name not in incomplete) else len(issues)
        steps.append(f"| {name} | {state} | {count} | {seconds}s |")
    lines.extend(["| 检查项 | 状态 | 命中数 | 耗时 |", "| --- | --- | ---: | ---: |",
                  *bounded(steps, 3500, "report.json")])
    if gate_rc:
        lines.extend(["", f"BotGate 退出码 `{gate_rc}`，详见 `report.json`。"])
    if valid_base:
        lines.extend(["", f"对比基线 `{base}`。"])
    return lines + gate_comparison_lines(comparison, diagnostics, comparable)


def gate_comparison_lines(comparison, diagnostics, comparable):
    lines = []
    status = comparison.get("status")
    if not comparable:
        reason = text(comparison.get("reason") or "未取得有效的基线比较结果。")
        lines.extend(["", f"⚠️ **本次 BotGate 未比较。** {reason}"])
        if diagnostics:
            lines.extend(["", f"**本次扫描命中 {len(diagnostics)} 项（待分类）**", "",
                          *bounded([line for _, line in sorted(diagnostics, key=lambda entry: entry[0])],
                                   6000, "report.json")])
        return lines

    added, fixed, stock = (comparison[key] for key in ("added_findings", "resolved_findings", "existing_findings"))
    prefix = "已比较的检查中，" if status == "partial" else ""
    lines.extend(["", f"**{prefix}新增 {len(added)} 项 · 已解决 {len(fixed)} 项 · 存量 {len(stock)} 项**"])
    artifact = "gate-comparison.json"
    for heading, findings, budget in (("新增问题", added, 4800), ("已解决的问题", fixed, 2200)):
        if findings:
            lines.extend(["", f"#### {heading}", "", *bounded(gate_finding_rows(findings), budget, artifact)])
    if status == "partial":
        lines.extend(["", f"⚠️ **部分检查未比较。** {text(comparison.get('reason'))}"])
        steps = [f"- **{text(item['step'], 100)}** · {text(item['reason'])}"
                 for item in comparison.get("uncompared_steps", [])]
        lines.extend(bounded(steps, 1100, artifact))
        unknown = comparison.get("unclassified_findings") or []
        if unknown:
            lines.extend(["", f"**本次命中 {len(unknown)} 项待分类**", "",
                          *bounded(gate_finding_rows(unknown), 2300, artifact)])
    if stock:
        lines.extend(["", "<details>", f"<summary>BotGate 存量问题（{len(stock)} 项）</summary>", "",
                      *bounded(gate_finding_rows(stock), 3400, artifact), "", "</details>"])
    return lines


def finding_rows(findings):
    rows = []
    for finding in findings:
        loc = finding.get("location") or {}
        _, place = location(finding.get("path") or finding.get("file"), loc.get("start_line"))
        rule = text(finding.get("code") or finding.get("rule_id") or "BotMetric", 100)
        message = text(finding.get("message") or finding.get("human_message") or finding.get("stable_subject"))
        rows.append(f"- **{rule}** {place} · {message}")
    return rows


def value_text(value, unit, delta=False):
    if not isinstance(value, (int, float)) or not math.isfinite(value):
        return "—"
    suffix = ""
    if unit == "ratio":
        value *= 100
        suffix = " 个百分点" if delta else "%"
    return f"{'+' if delta and value > 0 else ''}{value:,.6g}{suffix}"


def metric_section(metric, comparison):
    metrics = {entry["id"]: entry for entry in metric.get("metrics", []) if "id" in entry}
    targets = {entry["metric_id"]: entry for entry in metric.get("quality_targets", []) if "metric_id" in entry}
    base = comparison.get("base_sha") or ""
    compared = (comparison.get("status") == "compared" and re.fullmatch("[a-fA-F0-9]{40}", base)
                and isinstance(comparison.get("metric_deltas"), dict)
                and all(isinstance(comparison.get(key), list)
                        for key in ("added_findings", "existing_findings", "resolved_findings")))
    lines = ["### BotMetric 全仓度量", ""]
    if re.fullmatch("[a-fA-F0-9]{40}", base):
        lines.extend([f"对比基线 `{base}`。", ""])
    if compared:
        added = comparison["added_findings"]
        fixed = comparison["resolved_findings"]
        stock = comparison["existing_findings"]
        lines.extend([f"**新增 {len(added)} 项 · 已解决 {len(fixed)} 项 · 存量 {len(stock)} 项**", ""])
        if added:
            lines.extend(["#### 新增问题", "", *bounded(finding_rows(added), 6500, "metric-comparison.json"), ""])
        if fixed:
            lines.extend(["#### 已解决的问题", "", *bounded(finding_rows(fixed), 3000, "metric-comparison.json"), ""])
        deltas = comparison["metric_deltas"]
        changes = [f"| {text(METRICS.get(key, key))} | {value_text(deltas[key], metrics.get(key, {}).get('unit'), True)} |"
                   for key in dict.fromkeys([*METRICS, *sorted(deltas)]) if deltas.get(key)]
        if changes:
            lines.extend(["| 变化的全仓指标 | 相对基线 |", "| --- | ---: |",
                          *bounded(changes, 4200, "metric-comparison.json"), ""])
        else:
            lines.extend(["可比较的全仓指标数值没有变化。", ""])
    else:
        reason = text(comparison.get("reason") or "未取得有效的基线比较结果。")
        lines.extend([f"⚠️ **本次未比较，新增和存量均待确认。** {reason}", ""])
        current = metric.get("findings") or []
        if current:
            lines.extend([f"**本次全仓扫描命中 {len(current)} 项（待分类）**", "",
                          *bounded(finding_rows(current), 6500, "metric.json"), ""])
        if not metrics:
            lines.append("未取得有效的 `metric.json`。")
            return lines
        stock = []

    title = f"存量问题（{len(stock)} 项）和全仓指标当前值" if compared else "全仓指标当前值"
    lines.extend(["<details>", f"<summary>{title}</summary>", ""])
    if metrics:
        lines.extend(["| 全仓指标 | 当前值 | 目标 | 状态 |", "| --- | ---: | ---: | --- |"])
        for key, label in METRICS.items():
            if key not in metrics:
                continue
            entry = metrics[key]
            unit = entry.get("unit")
            target = targets.get(key, {})
            limit = target.get("target")
            goal = "—" if limit is None else ("≤" if target.get("operator") == "max" else "≥") + value_text(limit, unit)
            status = {"passed": "达标", "failed": "超标"}.get(target.get("status"), text(target.get("status")) or "统计")
            lines.append(f"| {label} | {value_text(entry.get('value'), unit)} | {goal} | {status} |")
    if stock:
        lines.extend(["", *bounded(finding_rows(stock), 6000, "metric-comparison.json")])
    lines.extend(["", "</details>"])
    return lines


def render(directory, gate_rc, gate_duration, warning=""):
    metric = metric_section(load_object(directory / "metric.json"), load_object(directory / "metric-comparison.json"))
    gate = gate_section(load_object(directory / "report.json"), load_object(directory / "gate-scope.json"), gate_rc,
                        staged_files(), warning, load_object(directory / "gate-comparison.json"))
    duration = f" gate_dur={gate_duration}" if gate_duration is not None else ""
    return "\n".join([f"<!-- CI_REPORT_V2: summary_owns_counts=1{duration} -->", "",
                      *metric, "", *gate])


if __name__ == "__main__":
    print(render(Path(sys.argv[1]), int(sys.argv[2]) if sys.argv[2] else None,
                 int(sys.argv[3]) if sys.argv[3] else None, sys.argv[4]))
