#!/usr/bin/env bash
set -euo pipefail

# 代码仓动态构建脚本（随 PR / 分支动态修改生效）
# 服务器通用外壳负责：PR 检视上锁与 Label 同步 -> 拉取目标分支并合并 PR -> 执行本脚本 -> 归档产物 -> 回写 GitCode

export PATH="$HOME/.cargo/bin:$PATH"

BOT_GATE_VERSION="${BOT_GATE_VERSION:-1.4.2}"
BOT_METRIC_VERSION="${BOT_METRIC_VERSION:-1.4.0}"
CI_TOOLS_CACHE="${CI_TOOLS_CACHE:-$HOME/.cache/ci-tools}"
GATE_PROFILE="${BOT_GATE_PROFILE:-pr}"
GATE_OUT_DIR="${BOT_GATE_OUT_DIR:-.botgate}"

ci_step() {
    local name=$1
    shift
    local start_ts dur status=0
    start_ts=$(date +%s)
    echo "=== [${name}] ==="
    if "$@"; then
        status=0
    else
        status=$?
    fi
    dur=$(( $(date +%s) - start_ts ))

    if [[ -n ${JENKINS_STAGE_REPORT:-} ]]; then
        STEP_NAME="$name" STEP_STATUS=$([[ $status -eq 0 ]] && echo PASS || echo FAIL) STEP_DUR="$dur" \
            python3 - <<'PY'
import json, os
path = os.environ["JENKINS_STAGE_REPORT"]
stages = []
if os.path.isfile(path):
    try:
        with open(path, "r", encoding="utf-8") as f:
            stages = json.load(f)
    except Exception:
        stages = []
stages.append({
    "name": os.environ["STEP_NAME"],
    "status": os.environ["STEP_STATUS"],
    "duration_s": int(os.environ["STEP_DUR"]),
})
with open(path, "w", encoding="utf-8") as f:
    json.dump(stages, f, ensure_ascii=False)
PY
    fi
    return "$status"
}

ensure_cargo_tool() {
    local crate=$1
    local bin=$2
    local version=$3
    local tool_root="${CI_TOOLS_CACHE}/${crate}-${version}"
    if [[ ! -x "${tool_root}/bin/${bin}" ]]; then
        echo "Installing ${crate} ${version} into ${tool_root}..."
        mkdir -p "${tool_root}"
        cargo install "${crate}" --version "${version}" --root "${tool_root}" --locked
    fi
    export PATH="${tool_root}/bin:$PATH"
}

prepare_ci_tools() {
    if ! command -v cargo-fmt >/dev/null 2>&1 || ! command -v cargo-clippy >/dev/null 2>&1; then
        rustup component add rustfmt clippy
    fi
    ensure_cargo_tool "bot-gate" "bot-gate" "${BOT_GATE_VERSION}"
    ensure_cargo_tool "bot-metric" "bot-metric" "${BOT_METRIC_VERSION}"

    bot-gate --version
    bot-metric --version
    bot-gate config validate bot-gate.toml
}

ci_step "Prepare Gate Tools" prepare_ci_tools

echo "=== [BotGate: ${GATE_PROFILE}] ==="
rm -rf -- "${GATE_OUT_DIR}"
gate_start=$(date +%s)
set +e
bot-gate run "${GATE_PROFILE}" --out-dir "${GATE_OUT_DIR}" --locked --strict-artifacts
gate_rc=$?
set -e
gate_dur=$(( $(date +%s) - gate_start ))

GATE_OUT_DIR="${GATE_OUT_DIR}" GATE_RC="${gate_rc}" GATE_DUR="${gate_dur}" python3 - <<'PY'
import json
import os
import subprocess

out_dir = os.environ["GATE_OUT_DIR"]
gate_rc = int(os.environ["GATE_RC"])
gate_dur = int(os.environ["GATE_DUR"])
report_path = os.path.join(out_dir, "report.json")
stage_path = os.environ.get("JENKINS_STAGE_REPORT", "")
summary_path = os.environ.get("CI_SUMMARY_FILE", "")

report = None
if os.path.isfile(report_path):
    try:
        with open(report_path, "r", encoding="utf-8") as fh:
            report = json.load(fh)
    except Exception:
        report = None

# 1. Export per-step status/duration to Jenkins stage table
if stage_path:
    stages = []
    if os.path.isfile(stage_path):
        try:
            with open(stage_path, "r", encoding="utf-8") as fh:
                stages = json.load(fh)
        except Exception:
            stages = []
    if isinstance(report, dict) and isinstance(report.get("steps"), list):
        for step in report["steps"]:
            if not isinstance(step, dict) or step.get("phase") != "run":
                continue
            raw_status = step.get("status", "")
            if raw_status == "passed":
                mapped = "PASS"
            elif raw_status == "skipped":
                mapped = "SKIP"
            else:
                mapped = "FAIL" if step.get("blocking", True) else "WARN"
            dur_s = max(0, int(round((step.get("durationMs") or 0) / 1000.0)))
            step_name = step.get("name") or step.get("component") or "step"
            stages.append({
                "name": f"Gate: {step_name}",
                "status": mapped,
                "duration_s": dur_s,
            })
    else:
        stages.append({
            "name": "Gate: bot-gate",
            "status": "PASS" if gate_rc == 0 else "FAIL",
            "duration_s": gate_dur,
        })
    with open(stage_path, "w", encoding="utf-8") as fh:
        json.dump(stages, fh, ensure_ascii=False)

# 2. Build rich Markdown summary for PR comment / inline review
sections = []

# Locate BotMetric JSON report
metric_path = os.path.join(out_dir, "metric.json")
if isinstance(report, dict) and not os.path.isfile(metric_path):
    for step in report.get("steps", []):
        if isinstance(step, dict) and step.get("component") == "metric":
            for art in step.get("artifacts") or []:
                if isinstance(art, str) and art.endswith(".json") and os.path.isfile(art):
                    metric_path = art
                    break

if os.path.isfile(metric_path):
    try:
        with open(metric_path, "r", encoding="utf-8") as fh:
            metric_data = json.load(fh)
        gate_info = metric_data.get("gate") or {}
        metrics_map = {
            m.get("id"): m for m in (metric_data.get("metrics") or [])
            if isinstance(m, dict) and m.get("id")
        }
        wanted = [
            ("size.nbnc_lines", "代码行数 (NBNC)"),
            ("file.lines.average", "平均文件行数"),
            ("function.lines.average", "平均函数行数"),
            ("complexity.cyclomatic.average", "平均圈复杂度"),
            ("duplication.code_ratio", "代码重复率"),
            ("duplication.file_exact_ratio", "文件重复率"),
            ("safety.unsafe_density", "Unsafe 密度"),
            ("rules.conformity.total", "规则遵从度"),
        ]
        lines = [
            f"### 📊 BotMetric 代码度量（结论：`{gate_info.get('status', metric_data.get('status', 'unknown'))}`，"
            f"阻塞发现：`{gate_info.get('blocking_findings', 0)}`）",
            "",
            "| 指标 | 数值 | 状态 |",
            "| --- | --- | --- |",
        ]
        matched = 0
        for mid, label in wanted:
            item = metrics_map.get(mid)
            if not item:
                continue
            matched += 1
            val = item.get("value")
            unit = item.get("unit", "")
            if unit == "ratio" and isinstance(val, (int, float)):
                val_str = f"{val * 100:.2f}%"
            elif isinstance(val, float):
                val_str = f"{val:.2f}"
            else:
                val_str = str(val)
            lines.append(f"| {label} | `{val_str}` | `{item.get('status', '-')}` |")
        if matched == 0:
            for item in (metric_data.get("metrics") or [])[:8]:
                val = item.get("value")
                unit = item.get("unit", "")
                val_str = f"{val * 100:.2f}%" if unit == "ratio" and isinstance(val, (int, float)) else str(val)
                lines.append(f"| `{item.get('id')}` | `{val_str}` | `{item.get('status', '-')}` |")
        sections.append("\n".join(lines))
    except Exception as exc:
        print(f"Warning: failed to parse metric report {metric_path}: {exc}")

if gate_rc != 0:
    exit_notes = {
        1: "存在阻塞性质量或度量发现条目",
        2: "BotGate CLI、配置或产物契约错误",
        3: "环境/工具链就绪阻塞或步骤超时",
        4: "存在必需步骤被跳过或仅生成计划",
    }
    sections.append(f"**BotGate 退出码 `{gate_rc}`**：{exit_notes.get(gate_rc, '门禁执行失败')}")

    fix_plan = subprocess.run(
        ["bot-gate", "report", "fix-plan", "--out-dir", out_dir],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, check=False,
    )
    if fix_plan.returncode == 0 and fix_plan.stdout.strip():
        sections.append("#### 🛠️ 修复建议\n\n```\n" + fix_plan.stdout.strip()[:4000] + "\n```")

    if isinstance(report, dict):
        diag_lines = []
        for step in report.get("steps", []):
            if not isinstance(step, dict) or not step.get("blocking", True):
                continue
            if step.get("status") not in ("failed", "blocked", "timed-out", "skipped"):
                continue
            sname = step.get("name") or step.get("component") or "step"
            why = step.get("failureSummary") or step.get("why") or step.get("reasonCode") or step.get("status")
            diag_lines.append(f"- **{sname}** (`{step.get('status')}`): {why}")
            for d in (step.get("diagnostics") or [])[:10]:
                loc = d.get("file") or "-"
                if d.get("line"):
                    loc += f":{d['line']}"
                    if d.get("column"):
                        loc += f":{d['column']}"
                code = f"[{d['code']}] " if d.get("code") else ""
                diag_lines.append(f"  - `{loc}` {code}{d.get('message', '')}")
            for tc in (step.get("testCases") or [])[:10]:
                if tc.get("status") != "passed":
                    diag_lines.append(f"  - test `{tc.get('name', '-')}`: {tc.get('status')} {tc.get('message', '')}")
        if diag_lines:
            sections.append("#### ❌ 失败细节\n\n" + "\n".join(diag_lines[:45]))
else:
    pr_comment = subprocess.run(
        ["bot-gate", "report", "pr-comment", "--out-dir", out_dir],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, check=False,
    )
    if pr_comment.returncode == 0 and pr_comment.stdout.strip():
        sections.append(pr_comment.stdout.strip()[:8000])
    elif os.path.isfile(os.path.join(out_dir, "report.md")):
        with open(os.path.join(out_dir, "report.md"), "r", encoding="utf-8", errors="replace") as fh:
            sections.append(fh.read().strip()[:8000])

summary_text = "\n\n".join(s for s in sections if s).strip()
if summary_text:
    print(summary_text)
    if summary_path:
        with open(summary_path, "w", encoding="utf-8") as fh:
            fh.write(summary_text + "\n")
PY

if [[ ${gate_rc} -ne 0 ]]; then
    exit "${gate_rc}"
fi

ci_step "Rust Release Build" cargo build --release --locked

if [[ -n ${CI_ARTIFACT_DIR:-} ]]; then
    for bin in codeagent-server codeagent-client codeagent-tui codeagent-plugin-pack; do
        if [[ -x "target/release/${bin}" ]]; then
            cp -a "target/release/${bin}" "${CI_ARTIFACT_DIR}/"
        fi
    done
    mkdir -p "${CI_ARTIFACT_DIR}/botgate"
    for f in report.json report.md metric.json; do
        if [[ -f "${GATE_OUT_DIR}/${f}" ]]; then
            cp -a "${GATE_OUT_DIR}/${f}" "${CI_ARTIFACT_DIR}/botgate/"
        fi
    done
fi
