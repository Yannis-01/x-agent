#!/usr/bin/env bash
set -euo pipefail

# ==============================================================================
# 【CI 流水线专用脚本 · 请勿在本地直接执行】
#
# 本脚本仅供 Jenkins CI 沙箱环境调用，强依赖平台注入的 CI SDK 命令
#（runWithLog / saveDist / saveLogs / saveReport）及预置的跨平台交叉编译工具链。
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
    for cmd in runWithLog saveDist saveLogs saveReport cargo rustc cargo-zigbuild cargo-xwin python3; do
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

# SSOT and public-boundary checks must fail the build before compiling.
python3 -B scripts/check_ssot_layout.py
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

# 1. 阻塞性构建检查：同时产出 Linux x86_64、Linux ARM64 与原生 Windows MSVC (.exe) 产物
BINS=(codeagent-core codeagent-server codeagent-client codeagent-tui codeagent-plugin-pack)
TARGET_ROOT="${CARGO_TARGET_DIR:-target}"
TARGET_ROOT="${TARGET_ROOT%/}"
X64_TARGET="${LINUX_X86_64_TARGET:-x86_64-unknown-linux-gnu}"
X64_ZIG_TARGET="${LINUX_X86_64_ZIG_TARGET:-x86_64-unknown-linux-gnu.2.28}"
ARM64_TARGET="${LINUX_ARM64_TARGET:-aarch64-unknown-linux-gnu}"
ARM64_ZIG_TARGET="${LINUX_ARM64_ZIG_TARGET:-aarch64-unknown-linux-gnu.2.28}"
WIN_TARGET="${WINDOWS_TARGET:-x86_64-pc-windows-msvc}"

# 按执行机实际 host 决定走原生构建还是交叉编译，避免未来异构集群节点将产物错标为 x86_64
HOST_TRIPLE=$(rustc -vV | sed -n 's/^host: //p' | tr -d '\r')
if [[ -z "${HOST_TRIPLE}" ]]; then
    echo "✖ 无法识别当前执行机的 rustc host 架构" >&2
    exit 1
fi

if [[ "${HOST_TRIPLE}" == "${X64_TARGET}" ]]; then
    runWithLog --name "Linux x86_64 Release Build" cargo-build-linux-x86_64.log \
        cargo build --release --locked
    X64_OUT_DIR="${TARGET_ROOT}/release"
else
    runWithLog --name "Linux x86_64 Release Build" cargo-build-linux-x86_64.log \
        cargo zigbuild --release --target "${X64_ZIG_TARGET}" --locked
    X64_OUT_DIR="${TARGET_ROOT}/${X64_TARGET}/release"
fi

runWithLog --name "Linux ARM64 Release Build" cargo-build-linux-arm64.log \
    cargo zigbuild --release --target "${ARM64_ZIG_TARGET}" --locked
ARM64_OUT_DIR="${TARGET_ROOT}/${ARM64_TARGET}/release"

XWIN_ARCH="${XWIN_ARCH:-x86_64}" runWithLog --name "Windows x86_64 Release Build (.exe)" cargo-build-windows-x86_64.log \
    cargo xwin build --release --target "${WIN_TARGET}" --locked
WIN_OUT_DIR="${TARGET_ROOT}/${WIN_TARGET}/release"

STAGE_DIST=""
cleanup_stage_dist() {
    if [[ -n "${STAGE_DIST:-}" && -d "${STAGE_DIST}" ]]; then
        rm -rf -- "${STAGE_DIST}"
    fi
    STAGE_DIST=""
}
trap cleanup_stage_dist EXIT
trap 'cleanup_stage_dist; exit 130' INT
trap 'cleanup_stage_dist; exit 143' TERM

STAGE_DIST=$(mktemp -d "${TMPDIR:-/tmp}/ci-dist.XXXXXX")
mkdir -p "${STAGE_DIST}/linux-x86_64" "${STAGE_DIST}/linux-arm64" "${STAGE_DIST}/windows-x86_64"

missing_bins=()
for bin in "${BINS[@]}"; do
    if [[ -f "${X64_OUT_DIR}/${bin}" && -x "${X64_OUT_DIR}/${bin}" ]]; then
        cp -f "${X64_OUT_DIR}/${bin}" "${STAGE_DIST}/linux-x86_64/${bin}"
    else
        missing_bins+=("linux-x86_64: ${X64_OUT_DIR}/${bin}")
    fi

    if [[ -f "${ARM64_OUT_DIR}/${bin}" && -x "${ARM64_OUT_DIR}/${bin}" ]]; then
        cp -f "${ARM64_OUT_DIR}/${bin}" "${STAGE_DIST}/linux-arm64/${bin}"
    else
        missing_bins+=("linux-arm64: ${ARM64_OUT_DIR}/${bin}")
    fi

    if [[ -f "${WIN_OUT_DIR}/${bin}.exe" && -s "${WIN_OUT_DIR}/${bin}.exe" ]]; then
        cp -f "${WIN_OUT_DIR}/${bin}.exe" "${STAGE_DIST}/windows-x86_64/${bin}.exe"
    else
        missing_bins+=("windows-x86_64: ${WIN_OUT_DIR}/${bin}.exe")
    fi
done

if (( ${#missing_bins[@]} > 0 )); then
    echo "✖ 构建产物完整性校验失败，以下预期产物缺失或无效：" >&2
    for item in "${missing_bins[@]}"; do
        echo "  - ${item}" >&2
    done
    exit 1
fi

saveDist "${STAGE_DIST}/linux-x86_64" "${STAGE_DIST}/linux-arm64" "${STAGE_DIST}/windows-x86_64"
cleanup_stage_dist

# 2. 非阻塞质量与度量检查：仅作 PR 评论展示，绝不导致构建失败
set +e
echo "=== [Prepare Gate Tools] ==="
prepare_ci_tools
tools_rc=$?

if [[ ${tools_rc} -ne 0 ]]; then
    saveReport <<EOF
> ⚠️ Gate 工具准备或配置校验失败（退出码 \`${tools_rc}\`），本次仅保留构建结果。
EOF
    exit 0
fi

echo "=== [BotGate: ${GATE_PROFILE} (non-blocking)] ==="
rm -rf -- "${GATE_OUT_DIR}"
gate_start=$(date +%s)
bot-gate run "${GATE_PROFILE}" --out-dir "${GATE_OUT_DIR}" --locked --strict-artifacts
gate_rc=$?
gate_dur=$(( $(date +%s) - gate_start ))

# 按需将各类检查日志与原始报告直接存入平台日志目录（纯存储，不拼接链接）
saveLogs \
    "${GATE_OUT_DIR}/logs" \
    "${GATE_OUT_DIR}/report.md" \
    "${GATE_OUT_DIR}/report.json" \
    "${GATE_OUT_DIR}/metric.json" \
    "${GATE_OUT_DIR}/report.sarif.json" \
    "${GATE_OUT_DIR}/junit.xml"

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
