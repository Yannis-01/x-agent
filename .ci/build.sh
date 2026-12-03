#!/usr/bin/env bash
set -euo pipefail

# ==============================================================================
# 【CI 流水线专用脚本 · 请勿在本地直接执行】
#
# 本脚本仅供 Jenkins CI 沙箱环境调用，强依赖平台注入的 CI SDK 命令
#（runWithLog / saveDist / saveLogs / saveReport）及预置的跨平台交叉编译工具链。
# MR 构建 Windows x86_64 Release，其他事件构建三端 Release。两者都运行 BotGate。
#
# 开发者本地日常构建与检查，请直接使用以下命令（无需运行本脚本）：
#   首次检出后，以及 OpenAPI 契约变更后，先生成 Rust SDK：
#        python3 -B scripts/export_openapi.py
#        python3 -B scripts/generate_rust_sdk.py
#   1. 本机常规构建：
#        cargo build                          # Debug 构建
#        cargo build --release --locked       # Release 构建
#   2. 本地测试与静态门禁：
#        cargo fmt --check
#        cargo clippy --all-targets --locked
#        cargo test --locked
#        bot-gate run pr                      # 若已安装 bot-gate，可执行完整本地门禁
#   3. 本地按需交叉编译（仅在需要产出其他平台二进制时按需执行）：
#      - Linux x86_64（兼容 glibc >= 2.28，需安装 zig 与 cargo-zigbuild）：
#          cargo zigbuild --release --target x86_64-unknown-linux-gnu.2.28 --locked
#      - Linux ARM64（兼容 glibc >= 2.28，需 rustup target add aarch64-unknown-linux-gnu 与 zig / cargo-zigbuild）：
#          cargo zigbuild --release --target aarch64-unknown-linux-gnu.2.28 --locked
#      - Windows x86_64 .exe（原生 MSVC，需 rustup target add x86_64-pc-windows-msvc 与 clang / lld / cargo-xwin）：
#          XWIN_ARCH=x86_64 cargo xwin build --release --target x86_64-pc-windows-msvc --locked
#      - Windows 上编 Linux 产物：推荐在 WSL2 中执行上述 cargo zigbuild 命令，或在 Windows 安装 zig + cargo-zigbuild
# ==============================================================================

export PATH="$HOME/.cargo/bin:$PATH"
# Cargo 以 git 依赖（固定标签）引入 Cordis，统一走系统 git 以复用流水线的 SSH 配置。
export CARGO_NET_GIT_FETCH_WITH_CLI=true

BOT_GATE_VERSION="${BOT_GATE_VERSION:-1.4.2}"
BOT_METRIC_VERSION="${BOT_METRIC_VERSION:-1.4.0}"
CI_TOOLS_CACHE="${CI_TOOLS_CACHE:-$HOME/.cache/ci-tools}"
GATE_PROFILE="${BOT_GATE_PROFILE:-pr}"
GATE_OUT_DIR="${BOT_GATE_OUT_DIR:-.botgate}"

# 校验 CI 流水线专用环境与必需工具链，防止在本地被误跑或工具缺失时静默降级
require_ci_env() {
    local missing=()
    if [[ "${CI:-}" != "true" ]]; then
        echo "✖ .ci/build.sh 仅限 CI 流水线沙箱环境使用（未检测到 CI=true）。本地开发请参考脚本顶部注释中的 cargo / bot-gate 命令。" >&2
        exit 1
    fi
    local required=(runWithLog saveDist saveLogs saveReport cargo rustc cargo-xwin python3)
    if [[ "${CI_EVENT:-}" != "merge_request" ]]; then
        required+=(cargo-zigbuild)
    fi
    for cmd in "${required[@]}"; do
        if ! command -v "${cmd}" >/dev/null 2>&1; then
            missing+=("${cmd}")
        fi
    done
    if (( ${#missing[@]} > 0 )); then
        echo "✖ CI 沙箱环境缺少必需命令: ${missing[*]}" >&2
        echo "  （若在本地手动验证，请直接使用脚本顶部注释中的 cargo / cargo zigbuild / cargo xwin 命令）" >&2
        exit 1
    fi
}

require_ci_env

require_cordis_access() {
    local script_dir
    script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
    local repository
    repository="$(sed -n 's/^cordis-rs = { git = "\([^"]*\)".*/\1/p' "${script_dir}/../Cargo.toml")"
    if [[ -z "${repository}" ]]; then
        echo "✖ 根 Cargo.toml 未声明 cordis-rs 的 git 依赖" >&2
        exit 1
    fi
    if ! git ls-remote --exit-code "${repository}" HEAD >/dev/null 2>&1; then
        echo "✖ 无法通过 SSH 读取 Cordis 仓库：${repository}" >&2
        echo "  CodeAgent 以 git 依赖（固定标签）引入 Cordis，流水线需要对该仓库的 SSH 读权限。" >&2
        exit 1
    fi
}

require_cordis_access

# SSOT and public-boundary checks must fail the build before compiling.
python3 -B scripts/check_ssot_layout.py
echo "检查插件目录是否与 contracts/core-plugins.json 同步"
python3 -B scripts/generate_core_plugin_catalog.py --check
python3 -B scripts/check_plugin_boundaries.py
python3 -B scripts/check_test_layout.py

# Rust SDK 源码由仓库内的 OpenAPI 契约生成，所有目标共用同一份源码。
if ! command -v rustfmt >/dev/null 2>&1; then
    rustup component add rustfmt
fi
runWithLog --name "Export OpenAPI contracts" export-openapi.log \
    python3 -B scripts/export_openapi.py
runWithLog --name "Generate Rust SDK" generate-rust-sdk.log \
    python3 -B scripts/generate_rust_sdk.py

# Each platform has a private Cargo target directory. One jobserver shares
# compiler slots across both the release commands and BotGate's Cargo children.
export BOT_GATE_VERSION BOT_METRIC_VERSION CI_TOOLS_CACHE GATE_PROFILE GATE_OUT_DIR
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
parallel_dir=$(mktemp -d "${TMPDIR:-/tmp}/ci-parallel.XXXXXX")
runner_pid=
cleanup_parallel() {
    trap '' HUP INT TERM
    if [[ -n "$runner_pid" ]]; then
        kill -TERM "$runner_pid" 2>/dev/null || true
        wait "$runner_pid" 2>/dev/null || true
    fi
    rm -rf -- "$parallel_dir"
}
trap cleanup_parallel EXIT
cancelled=0
trap 'cancelled=129' HUP
trap 'cancelled=130' INT
trap 'cancelled=143' TERM
python3 -B "$script_dir/parallel.py" "${CARGO_BUILD_JOBS:-$(nproc)}" "$parallel_dir" \
    "$script_dir/release.sh" "$script_dir/botgate.sh" &
runner_pid=$!
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
if (( cancelled )); then exit "$cancelled"; fi
runner_rc=0
wait "$runner_pid" || runner_rc=$?
runner_pid=
if (( runner_rc )) && [[ ${CI_EVENT:-} != merge_request || ! -s "$parallel_dir/gate.status" ]]; then
    exit "$runner_rc"
fi

# A release can fail just after Gate flushed its status and before the scheduler recorded its exit.
worker_rc=0
if [[ -f "$parallel_dir/gate.worker" ]]; then
    read -r worker_rc < "$parallel_dir/gate.worker"
elif (( ! runner_rc )); then
    exit 1
fi

cat "$parallel_dir/botgate-console.log"
saveLogs "$parallel_dir/botgate-console.log" || true
gate_warning=
if (( worker_rc != 0 )) || ! read -r tools_rc gate_rc gate_dur < "$parallel_dir/gate.status"; then
    gate_warning="BotGate 检查进程未正常完成（退出码 \`$worker_rc\`），详见 botgate-console.log。"
    gate_rc=
    gate_dur=
elif (( tools_rc != 0 )); then
    gate_warning="Gate 工具准备或配置校验失败（退出码 \`$tools_rc\`）"
    if [[ "${CI_EVENT:-}" == "merge_request" ]]; then
        gate_warning+="。"
    else
        gate_warning+="，本次仅保留构建结果。"
    fi
    gate_rc=
    gate_dur=
fi
if [[ -n "$gate_warning" && "${CI_EVENT:-}" != "merge_request" ]]; then
    printf '> ⚠️ %s\n' "$gate_warning" | saveReport || true
    exit 0
fi

set +e
report_dir="$GATE_OUT_DIR"
if [[ "${CI_EVENT:-}" == "merge_request" && ! -f "$parallel_dir/gate.output-ready" ]]; then
    # The worker may have failed before clearing the previous build's output.
    report_dir="$parallel_dir/no-gate-output"
fi
# 按需将各类检查日志与原始报告直接存入平台日志目录（纯存储，不拼接链接）
saveLogs \
    "$report_dir/logs" \
    "$report_dir/report.md" \
    "$report_dir/report.json" \
    "$report_dir/metric.json" \
    "$report_dir/report.sarif.json" \
    "$report_dir/junit.xml"

if [[ "${CI_EVENT:-}" == "merge_request" ]]; then
    saveLogs "$report_dir/gate-scope.json" "$report_dir/gate-comparison.json" "$report_dir/metric-comparison.json" || true
    mr_summary="$parallel_dir/mr-summary.md"
    wiki_input="$parallel_dir/wiki-input.md"
    if ! python3 -B "$script_dir/mr_report.py" "$report_dir" "$gate_rc" "$gate_dur" "$gate_warning" \
            "$wiki_input" "$(git rev-parse --verify HEAD)" > "$mr_summary"; then
        printf '%s\n' '<!-- CI_REPORT_V2: summary_owns_counts=1 review_table=1 -->' '' \
            '| 质量检查 | 报告生成失败 | 🔴 未能比较 | — | — |' '' \
            '<details>' '<summary>质量检查 · 未能比较</summary>' '' \
            '报告生成失败，详见归档中的检查日志。' '' '</details>' > "$mr_summary"
    elif [[ -s "$wiki_input" ]]; then
        # Jenkins runs the registered publication hook after accepting this build's report.
        if ! saveLogs "$wiki_input" "$script_dir/wiki-publish.sh"; then
            echo "Wiki 存量问题归档失败，详见本次比较报告。" >&2
        fi
    fi
    saveReport < "$mr_summary" || cat "$mr_summary"
    exit "$runner_rc"
fi

GATE_OUT_DIR="${GATE_OUT_DIR}" GATE_RC="${gate_rc}" GATE_DUR="${gate_dur}" BOT_GATE_VER="${BOT_GATE_VERSION}" BOT_METRIC_VER="${BOT_METRIC_VERSION}" python3 - <<'PY'
import json
import os
import re
import shutil
import subprocess

try:
    out_dir = os.environ["GATE_OUT_DIR"]
    gate_rc = int(os.environ["GATE_RC"])
    gate_dur = int(os.environ["GATE_DUR"])
    gate_ver = os.environ.get("BOT_GATE_VER", "1.4.2")
    metric_ver = os.environ.get("BOT_METRIC_VER", "1.4.0")
    report_path = os.path.join(out_dir, "report.json")
    cwd_prefix = os.getcwd().rstrip("/\\").replace("\\", "/") + "/"

    def rel_path(p):
        if not p:
            return "-"
        norm = str(p).replace("\\", "/")
        if norm.startswith(cwd_prefix):
            return norm[len(cwd_prefix):]
        marker = "/CodeAgentCore/"
        if marker in norm:
            return norm.split(marker, 1)[1]
        return norm

    def fmt_dur(sec):
        total = max(0, int(sec))
        m, s = divmod(total, 60)
        return f"{m}m {s}s" if m > 0 else f"{s}s"

    def detect_changed_files():
        changed = set()
        target = os.environ.get("CI_TARGET_BRANCH", "").strip()
        head_sha = os.environ.get("CI_HEAD_SHA", "").strip()
        cmds = []
        if os.environ.get("CI_EVENT") == "merge_request" and target:
            cmds.append(["git", "diff", "--name-only", f"origin/{target}"])
            if head_sha:
                cmds.append(["git", "diff", "--name-only", f"origin/{target}...{head_sha}"])
        cmds.append(["git", "diff", "--name-only", "--cached"])
        for cmd in cmds:
            res = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, check=False)
            if res.returncode == 0:
                for line in res.stdout.splitlines():
                    p = line.strip().replace("\\", "/")
                    if p:
                        changed.add(p)
        return changed

    changed_files = detect_changed_files()

    report = None
    if os.path.isfile(report_path):
        try:
            with open(report_path, "r", encoding="utf-8") as fh:
                report = json.load(fh)
        except Exception:
            report = None

    sections = []
    pr_hits_total = 0
    repo_hits_total = 0

    # --- 2. BotGate 静态与规范检查 ---
    gate_lines = [f"### 2. 🛡️ BotGate 静态与规范检查（`v{gate_ver}`）", ""]
    desc_map = {
        "fmt": "Rust 代码格式 (`rustfmt`)",
        "check": "编译与类型检查 (`cargo check`)",
        "clippy": "静态代码 Lint (`cargo clippy`)",
        "doc-check": "文档注释与链接 (`rustdoc`)",
        "test-layout": "测试目录布局规范 (`check_test_layout.py`)",
        "schema-contracts": "Schema 契约单测 (`schemas/tests`)",
    }

    bg_pr_items = []
    bg_repo_steps = []

    if isinstance(report, dict) and isinstance(report.get("steps"), list):
        gate_lines.extend([
            "| 检查工具 / 子项 | 检查内容 | 状态 | 本次改动命中 | 全仓存量 | 耗时 |",
            "| :--- | :--- | :---: | :---: | :---: | ---: |",
        ])
        for step in report["steps"]:
            if not isinstance(step, dict) or step.get("phase") != "run":
                continue
            sname = str(step.get("name") or step.get("component") or "step")
            if sname == "metric" or step.get("component") == "metric":
                continue
            st = step.get("status", "")
            dur_s = max(0, int(round((step.get("durationMs") or 0) / 1000.0)))

            items = []
            for d in (step.get("diagnostics") or []):
                if not isinstance(d, dict):
                    continue
                rf = rel_path(d.get("file"))
                loc = rf
                if d.get("line"):
                    loc += f":{d['line']}"
                    if d.get("column"):
                        loc += f":{d['column']}"
                items.append({
                    "file": rf,
                    "loc": loc,
                    "code": str(d.get("code") or sname),
                    "level": str(d.get("level") or "warning").lower(),
                    "message": str(d.get("message") or "").strip(),
                })
            for tc in (step.get("testCases") or []):
                if not isinstance(tc, dict) or tc.get("status") == "passed":
                    continue
                rf = rel_path(tc.get("file"))
                items.append({
                    "file": rf,
                    "loc": f"test:{tc.get('name', '-')}",
                    "code": sname,
                    "level": "error",
                    "message": f"{tc.get('status', 'failed')} {tc.get('message', '')}".strip(),
                })
            if st not in ("passed", "skipped") and not items:
                raw_hint = step.get("stderrPreview") or step.get("stdoutPreview") or step.get("failureSummary") or step.get("why") or st
                hint_lines = [
                    ln.strip() for ln in str(raw_hint).splitlines()
                    if ln.strip() and not ln.strip().startswith("Checking ")
                ]
                msg = (hint_lines[0] if hint_lines else str(st)).replace(cwd_prefix, "")[:240]
                items.append({
                    "file": "-",
                    "loc": sname,
                    "code": str(step.get("reasonCode") or sname),
                    "level": "warning",
                    "message": msg,
                })

            step_pr = [it for it in items if it["file"] in changed_files]
            step_repo = [it for it in items if it["file"] not in changed_files]
            pr_hits_total += len(step_pr)
            repo_hits_total += len(step_repo)

            if st == "passed":
                st_text = "✅ 通过"
            elif st == "skipped":
                st_text = "⏭️ 跳过"
            else:
                st_text = "⚠️ 有提示"

            pr_cell = f"**{len(step_pr)}**" if step_pr else "0"
            gate_lines.append(
                f"| **{sname}** | {desc_map.get(sname, sname)} | {st_text} | {pr_cell} | {len(step_repo)} | {fmt_dur(dur_s)} |"
            )

            for it in step_pr:
                bg_pr_items.append((sname, it))
            if step_repo:
                bg_repo_steps.append((sname, len(step_pr), step_repo))

        if bg_pr_items:
            gate_lines.extend([
                "",
                f"#### 🎯 本次 PR 变更文件 · BotGate 检出问题（共 {len(bg_pr_items)} 项）",
                "",
            ])
            for sname, it in bg_pr_items[:100]:
                icon = "🔴" if it["level"] == "error" else "🟡"
                gate_lines.append(
                    f"- {icon} **{sname}** `{it['loc']}` **`[{it['code']}]`** `{it['message']}`"
                )
            if len(bg_pr_items) > 100:
                gate_lines.append(f"- *（另有 {len(bg_pr_items) - 100} 项请查看已保存的 `report.json` 日志文件）*")

        for sname, pr_cnt, repo_items in bg_repo_steps:
            total_cnt = pr_cnt + len(repo_items)
            gate_lines.extend([
                "",
                "<details>",
                f"<summary>⚠️ <b>{sname} 静态检查明细（共 {total_cnt} 项：本次改动 {pr_cnt} 项 / 仓库存量 {len(repo_items)} 项）</b> — 点击展开</summary>",
                "",
            ])
            by_code = {}
            for it in repo_items:
                by_code.setdefault(it["code"], []).append(it)
            for code, group in sorted(by_code.items(), key=lambda kv: (-len(kv[1]), kv[0])):
                gate_lines.append(f"**`[{code}]`（{len(group)} 项）**")
                for it in group[:150]:
                    icon = "🔴" if it["level"] == "error" else "🟡"
                    gate_lines.append(f"- {icon} `{it['loc']}` — `{it['message']}`")
                if len(group) > 150:
                    gate_lines.append(f"- *（该规则另有 {len(group) - 150} 项，完整列表见已保存的 `report.json`）*")
                gate_lines.append("")
            gate_lines.append("</details>")
    else:
        gate_lines.append(f"> ⚠️ BotGate 退出码 `{gate_rc}`，未生成 `report.json`。")

    sections.append("\n".join(gate_lines).strip())

    # --- 3. BotMetric 代码质量度量 ---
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

            metrics_map = {
                m.get("id"): m for m in (metric_data.get("metrics") or [])
                if isinstance(m, dict) and m.get("id")
            }
            targets_map = {
                t.get("metric_id"): t for t in (metric_data.get("quality_targets") or [])
                if isinstance(t, dict) and t.get("metric_id")
            }

            def fmt_val(val, unit, mid):
                if mid == "size.nbnc_lines" and isinstance(val, (int, float)):
                    return f"{int(round(val)):,}"
                if unit == "ratio" and isinstance(val, (int, float)):
                    return f"{val * 100:.2f}%"
                if isinstance(val, float):
                    return f"{val:.2f}"
                return str(val)

            def fmt_target(mid, unit):
                t = targets_map.get(mid)
                if not t or t.get("target") is None:
                    return "-", "ℹ️ 统计"
                tv = t["target"]
                op = "≤" if t.get("operator") == "max" else "≥"
                if unit == "ratio" and isinstance(tv, (int, float)):
                    tv_str = f"{op} {tv * 100:.1f}%"
                elif isinstance(tv, float) and tv.is_integer() and mid in ("file.lines.average", "function.lines.average"):
                    tv_str = f"{op} {int(tv)}"
                elif isinstance(tv, (int, float)):
                    tv_str = f"{op} {tv:.1f}"
                else:
                    tv_str = f"{op} {tv}"
                st_str = "✅ 达标" if t.get("status") == "passed" else "⚠️ 超标"
                return f"`{tv_str}`", st_str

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
            metric_lines = [
                f"### 3. 📊 BotMetric 代码质量度量（`v{metric_ver}`）",
                "",
                "| 度量维度 | 当前数值 | 目标阈值 | 状态 |",
                "| :--- | :---: | :---: | :---: |",
            ]
            for mid, label in wanted:
                item = metrics_map.get(mid)
                if not item:
                    continue
                unit = item.get("unit", "")
                val_str = fmt_val(item.get("value"), unit, mid)
                t_str, st_str = fmt_target(mid, unit)
                metric_lines.append(f"| **{label}** | `{val_str}` | {t_str} | {st_str} |")

            def describe_finding(fitem):
                code = str(fitem.get("code") or "METRIC")
                sev = str(fitem.get("severity") or "warning").lower()
                rf = rel_path(fitem.get("path") or fitem.get("file"))
                loc_obj = fitem.get("location") or {}
                sl = loc_obj.get("start_line")
                el = loc_obj.get("end_line")
                if sl and el and sl != el:
                    loc = f"{rf}:{sl}-{el}"
                elif sl:
                    loc = f"{rf}:{sl}"
                else:
                    loc = rf

                msg = str(fitem.get("message") or fitem.get("human_message") or "").strip()
                mag = 0
                desc = f"`{msg}`"
                thresh = None

                m_cc = re.match(r"function `([^`]+)` has cyclomatic complexity (\d+),\s*exceeding (\d+)", msg)
                m_len = re.match(r"function `([^`]+)` has (\d+) body lines,\s*exceeding (\d+)", msg)
                m_dup = re.match(r"duplicated code block:\s*(\d+)\s*NBNC lines", msg)
                if m_cc:
                    fn, val, th = m_cc.groups()
                    mag = int(val)
                    thresh = int(th)
                    desc = f"函数 `{fn}` 圈复杂度 **`{val}`**（阈值 {th}）"
                elif m_len:
                    fn, val, th = m_len.groups()
                    mag = int(val)
                    thresh = int(th)
                    desc = f"函数 `{fn}` 有效行数 **`{val}`**（阈值 {th}）"
                elif m_dup:
                    val = m_dup.group(1)
                    mag = int(val)
                    rels = []
                    for r in (fitem.get("related_locations") or []):
                        if isinstance(r, dict):
                            rp = rel_path(r.get("path") or r.get("file"))
                            if rp and rp != "-":
                                rels.append(f"`{rp}`")
                    rel_suffix = f"（与 {', '.join(rels)} 重复）" if rels else ""
                    desc = f"重复 **`{val}`** 行{rel_suffix}"
                else:
                    nums = re.findall(r"\d+", msg)
                    if nums:
                        mag = int(nums[0])

                return {
                    "code": code,
                    "sev": sev,
                    "file": rf,
                    "sl": int(sl or 0),
                    "loc": loc,
                    "mag": mag,
                    "thresh": thresh,
                    "desc": desc,
                    "help": str(fitem.get("help") or "").strip(),
                }

            findings = [
                describe_finding(x) for x in (metric_data.get("findings") or [])
                if isinstance(x, dict)
            ]
            pr_findings = [f for f in findings if f["file"] in changed_files]
            repo_findings = [f for f in findings if f["file"] not in changed_files]
            pr_hits_total += len(pr_findings)
            repo_hits_total += len(repo_findings)

            if pr_findings:
                metric_lines.extend([
                    "",
                    f"#### 🎯 本次 PR 变更文件 · BotMetric 检出问题（共 {len(pr_findings)} 项）",
                    "",
                ])
                for f in sorted(pr_findings, key=lambda x: (x["sev"] != "error", -x["mag"], x["file"], x["sl"]))[:100]:
                    icon = "🔴" if f["sev"] == "error" else "🟡"
                    help_txt = f"（建议：{f['help']}）" if f["help"] else ""
                    metric_lines.append(f"- {icon} `{f['loc']}` **`[{f['code']}]`** — {f['desc']}{help_txt}")

            if repo_findings:
                grouped = {}
                for f in repo_findings:
                    grouped.setdefault(f["code"], []).append(f)
                preferred_order = ["BM004", "BM001", "BM003", "BM006", "BM002", "BM005"]
                ordered_codes = [c for c in preferred_order if c in grouped] + sorted(
                    c for c in grouped if c not in preferred_order
                )
                for code in ordered_codes:
                    grp = sorted(grouped[code], key=lambda x: (-x["mag"], x["file"], x["sl"]))
                    has_err = any(x["sev"] == "error" for x in grp)
                    icon = "🔴" if has_err else "🟡"
                    th = next((x["thresh"] for x in grp if x["thresh"]), None)
                    if code == "BM004":
                        title = f"BotMetric · 圈复杂度超限 [BM004]（阈值 &gt; {th or 50}，共 {len(grp)} 项）"
                    elif code == "BM001":
                        title = f"BotMetric · 超长函数 [BM001]（阈值 &gt; {th or 300} 行，共 {len(grp)} 项）"
                    elif code == "BM003":
                        title = f"BotMetric · 超大文件 [BM003]（阈值 &gt; {th or 2500} 行，共 {len(grp)} 项）"
                    elif code == "BM006":
                        title = f"BotMetric · 重复代码块 [BM006]（≥ 10 行，共 {len(grp)} 项）"
                    elif code == "BM002":
                        title = f"BotMetric · Unsafe 代码使用 [BM002]（共 {len(grp)} 项）"
                    elif code == "BM005":
                        title = f"BotMetric · 质量目标超限 [BM005]（共 {len(grp)} 项）"
                    else:
                        title = f"BotMetric · 检查项 [{code}]（共 {len(grp)} 项）"

                    metric_lines.extend([
                        "",
                        "<details>",
                        f"<summary>{icon} <b>{title}</b> — 点击展开</summary>",
                        "",
                    ])
                    for f in grp[:150]:
                        metric_lines.append(f"- `{f['loc']}` — {f['desc']}")
                    if len(grp) > 150:
                        metric_lines.append(f"- *（另有 {len(grp) - 150} 项，完整列表见已保存的 `metric.json`）*")
                    metric_lines.extend(["", "</details>"])

            sections.append("\n".join(metric_lines).strip())
        except Exception as exc:
            print(f"Warning: failed to parse metric report {metric_path}: {exc}")

    header = f"<!-- CI_REPORT_V2: pr_hits={pr_hits_total} repo_hits={repo_hits_total} gate_dur={gate_dur} -->"
    summary_text = "\n\n".join(s for s in sections if s).strip()
    if summary_text:
        full_summary = f"{header}\n\n{summary_text}"
        save_report_bin = shutil.which("saveReport")
        published = False
        if save_report_bin:
            res = subprocess.run([save_report_bin], input=full_summary, text=True, check=False)
            if res.returncode == 0:
                published = True
                print(
                    f"[saveReport] 已生成 PR 质量门禁报告 "
                    f"(本次改动命中 {pr_hits_total} 项, 仓库存量 {repo_hits_total} 项, 耗时 {fmt_dur(gate_dur)})"
                )
            else:
                print(f"Warning: saveReport exited with code {res.returncode}; printing full summary to stdout:")
        if not published:
            print(full_summary)
except Exception as exc:
    print(f"Warning: non-blocking BotGate summary generation failed: {exc}")
PY

exit 0
