#!/usr/bin/env bash
set -euo pipefail

# =======================================================================
# 【CI 流水线专用脚本 · 请勿在本地直接执行】
#
# 本脚本仅供 Jenkins CI 沙箱环境调用，强依赖平台注入的 CI SDK 命令
#（runWithLog / saveDist / saveLogs / saveReport）及预置的跨平台交叉编译工具链。
# MR 构建 Windows x86_64 Release，其他事件构建三端 Release。两者都运行 BotGate。
#
# 开发者本地日常构建与检查，请直接使用以下命令（无需运行本脚本）：
#   首次检出后，以及 OpenAPI 契约变更后，先生成 Rust、TypeScript 和 Python SDK：
#        python3 -B scripts/export_openapi.py
#        python3 -B scripts/generate_rust_sdk.py --from-source
#        bash .ci/build-typescript-sdk.sh
#        bash .ci/build-python-sdk.sh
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
# =======================================================================

export PATH="$HOME/.cargo/bin:$PATH"
# Cargo 从上游默认分支解析 Git 依赖，使用系统 Git 的流水线认证配置。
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

bash .ci/check-core.sh

# Rust SDK 源码由仓库内的 OpenAPI 契约生成，所有目标共用同一份源码。
if ! command -v rustfmt >/dev/null 2>&1; then
    rustup component add rustfmt
fi
runWithLog --name "Export OpenAPI contracts" export-openapi.log \
    python3 -B scripts/export_openapi.py
runWithLog --name "Generate Rust SDK" generate-rust-sdk.log \
    python3 -B scripts/generate_rust_sdk.py --from-source
sdk_rc=0
runWithLog --name "Generate and compile TypeScript SDK" build-typescript-sdk.log \
    bash .ci/build-typescript-sdk.sh || sdk_rc=$?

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

python_rc=0
wheel_dir="$parallel_dir/python-sdk"
if runWithLog --name "Generate Python SDK bindings and build wheel" build-python-sdk.log \
        bash .ci/build-python-sdk.sh "$wheel_dir"; then
    wheels=("$wheel_dir"/*.whl)
    if [[ -f "${wheels[0]}" ]]; then
        saveDist "${wheels[@]}" || python_rc=$?
    else
        echo "Python SDK build produced no wheel" >&2
        python_rc=1
    fi
else
    python_rc=$?
fi
if (( sdk_rc == 0 )); then sdk_rc=$python_rc; fi

rust_sdk_rc=0
runWithLog --name "Build and verify Rust SDK packages" package-rust-sdks.log \
    python3 -B scripts/package_rust_sdks.py --save-dist --out-dir "$parallel_dir/rust-sdk" || rust_sdk_rc=$?
if (( sdk_rc == 0 )); then sdk_rc=$rust_sdk_rc; fi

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
    exit "$sdk_rc"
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
    if (( runner_rc )); then exit "$runner_rc"; fi
    exit "$sdk_rc"
fi

branch_summary="$parallel_dir/branch-summary.md"
if GATE_OUT_DIR="$GATE_OUT_DIR" GATE_RC="$gate_rc" GATE_DUR="$gate_dur" \
        BOT_GATE_VER="$BOT_GATE_VERSION" BOT_METRIC_VER="$BOT_METRIC_VERSION" \
        python3 -B "$script_dir/branch_report.py" > "$branch_summary"; then
    if [[ -s "$branch_summary" ]]; then
        saveReport < "$branch_summary" || cat "$branch_summary"
    fi
fi
exit "$sdk_rc"
