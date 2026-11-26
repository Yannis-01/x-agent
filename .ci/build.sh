#!/usr/bin/env bash
set -euo pipefail

# 代码仓动态构建脚本（随 PR / 分支动态修改生效）
# 仅 Release 构建失败会阻塞流水线；BotGate / BotMetric 检查结果仅作为 PR 评论输出，不阻塞合入

export PATH="$HOME/.cargo/bin:$PATH"

BOT_GATE_VERSION="${BOT_GATE_VERSION:-1.4.2}"
BOT_METRIC_VERSION="${BOT_METRIC_VERSION:-1.4.0}"
CI_TOOLS_CACHE="${CI_TOOLS_CACHE:-$HOME/.cache/ci-tools}"
GATE_PROFILE="${BOT_GATE_PROFILE:-pr}"
GATE_OUT_DIR="${BOT_GATE_OUT_DIR:-.botgate}"

record_stage() {
    local name=$1
    local status_str=$2
    local dur=$3
    if [[ -n ${JENKINS_STAGE_REPORT:-} ]]; then
        STEP_NAME="$name" STEP_STATUS="$status_str" STEP_DUR="$dur" \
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
}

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
    record_stage "$name" "$([[ $status -eq 0 ]] && echo PASS || echo FAIL)" "$dur"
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

# 1. 唯一阻塞性检查：Release 构建失败直接退出报错
ci_step "Rust Release Build" cargo build --release --locked

if [[ -n ${CI_ARTIFACT_DIR:-} ]]; then
    for bin in codeagent-server codeagent-client codeagent-tui codeagent-plugin-pack; do
        if [[ -x "target/release/${bin}" ]]; then
            cp -a "target/release/${bin}" "${CI_ARTIFACT_DIR}/"
        fi
    done
fi

# 2. 非阻塞质量与度量检查：仅作 PR 评论展示，绝不导致构建失败
set +e
tools_start=$(date +%s)
echo "=== [Prepare Gate Tools] ==="
prepare_ci_tools
tools_rc=$?
tools_dur=$(( $(date +%s) - tools_start ))

if [[ ${tools_rc} -ne 0 ]]; then
    record_stage "Prepare Gate Tools" "WARN" "${tools_dur}"
    if [[ -n ${CI_SUMMARY_FILE:-} ]]; then
        printf '%s\n' "> ⚠️ Gate 工具准备或配置校验失败（退出码 \`${tools_rc}\`），本次仅保留构建结果。" > "${CI_SUMMARY_FILE}"
    fi
    exit 0
fi
record_stage "Prepare Gate Tools" "PASS" "${tools_dur}"

echo "=== [BotGate: ${GATE_PROFILE} (non-blocking)] ==="
rm -rf -- "${GATE_OUT_DIR}"
gate_start=$(date +%s)
bot-gate run "${GATE_PROFILE}" --out-dir "${GATE_OUT_DIR}" --locked --strict-artifacts
gate_rc=$?
gate_dur=$(( $(date +%s) - gate_start ))

GATE_OUT_DIR="${GATE_OUT_DIR}" GATE_RC="${gate_rc}" GATE_DUR="${gate_dur}" python3 - <<'PY'
import json
import os
import subprocess

try:
    out_dir = os.environ["GATE_OUT_DIR"]
    gate_rc = int(os.environ["GATE_RC"])
    gate_dur = int(os.environ["GATE_DUR"])
    report_path = os.path.join(out_dir, "report.json")
    stage_path = os.environ.get("JENKINS_STAGE_REPORT", "")
    summary_path = os.environ.get("CI_SUMMARY_FILE", "")
    cwd_prefix = os.getcwd().rstrip("/") + "/"

    def rel_path(p):
        if not p:
            return "-"
        return p[len(cwd_prefix):] if p.startswith(cwd_prefix) else p

    report = None
    if os.path.isfile(report_path):
        try:
            with open(report_path, "r", encoding="utf-8") as fh:
                report = json.load(fh)
        except Exception:
            report = None

    # 导出各子步骤状态到 Jenkins 阶段表（非 PASS/SKIP 一律映射为 WARN，不标 FAIL）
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
                    mapped = "WARN"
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
                "status": "PASS" if gate_rc == 0 else "WARN",
                "duration_s": gate_dur,
            })
        with open(stage_path, "w", encoding="utf-8") as fh:
            json.dump(stages, fh, ensure_ascii=False)

    sections = []

    # 1. BotMetric 代码度量卡片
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
            sev_counts = gate_info.get("findings_by_severity") or {}
            sev_text = ", ".join(f"{k}: {v}" for k, v in sorted(sev_counts.items())) or "无"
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
                f"阻塞发现：`{gate_info.get('blocking_findings', 0)}`，问题分布：`{sev_text}`）",
                "",
                "| 指标 | 数值 | 状态 |",
                "| --- | --- | --- |",
            ]
            for mid, label in wanted:
                item = metrics_map.get(mid)
                if not item:
                    continue
                val = item.get("value")
                unit = item.get("unit", "")
                if unit == "ratio" and isinstance(val, (int, float)):
                    val_str = f"{val * 100:.2f}%"
                elif isinstance(val, float):
                    val_str = f"{val:.2f}"
                else:
                    val_str = str(val)
                lines.append(f"| {label} | `{val_str}` | `{item.get('status', '-')}` |")
            sections.append("\n".join(lines))
        except Exception as exc:
            print(f"Warning: failed to parse metric report {metric_path}: {exc}")

    # 2. BotGate 代码检查结果（纯评论提示）
    gate_lines = ["### 🛡️ BotGate 代码检查结果"]
    if gate_rc == 0:
        gate_lines.append("")
        gate_lines.append("✅ 所有静态检查与度量项均通过。")
        pr_comment = subprocess.run(
            ["bot-gate", "report", "pr-comment", "--out-dir", out_dir],
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, check=False,
        )
        if pr_comment.returncode == 0 and pr_comment.stdout.strip():
            gate_lines.append("")
            gate_lines.append(pr_comment.stdout.strip()[:8000])
    else:
        gate_lines.append("")
        gate_lines.append("> ⚠️ 以下为门禁与度量检出的待改进项（当前仅作评论提示，不阻塞构建与合入）：")
        if isinstance(report, dict):
            diag_lines = []
            for step in report.get("steps", []):
                if not isinstance(step, dict) or step.get("phase") != "run":
                    continue
                st = step.get("status")
                if st in ("passed", "skipped"):
                    continue
                sname = step.get("name") or step.get("component") or "step"
                why = step.get("failureSummary") or step.get("why") or step.get("reasonCode") or st
                diag_lines.append(f"- **{sname}** (`{st}`): {why}")
                for d in (step.get("diagnostics") or [])[:10]:
                    loc = rel_path(d.get("file"))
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
                gate_lines.append("")
                gate_lines.extend(diag_lines[:60])
        else:
            gate_lines.append("")
            gate_lines.append(f"- BotGate 退出码 `{gate_rc}`，未生成 `report.json`。")
    sections.append("\n".join(gate_lines))

    summary_text = "\n\n".join(s for s in sections if s).strip()
    if summary_text:
        print(summary_text)
        if summary_path:
            with open(summary_path, "w", encoding="utf-8") as fh:
                fh.write(summary_text + "\n")
except Exception as exc:
    print(f"Warning: non-blocking BotGate summary generation failed: {exc}")
PY

if [[ -n ${CI_ARTIFACT_DIR:-} ]]; then
    mkdir -p "${CI_ARTIFACT_DIR}/botgate"
    for f in report.json report.md metric.json; do
        if [[ -f "${GATE_OUT_DIR}/${f}" ]]; then
            cp -a "${GATE_OUT_DIR}/${f}" "${CI_ARTIFACT_DIR}/botgate/"
        fi
    done
fi

exit 0
