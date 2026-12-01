#!/usr/bin/env bash
set -euo pipefail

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
