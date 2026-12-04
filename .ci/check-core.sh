#!/usr/bin/env bash
set -euo pipefail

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
        echo "✖ 无法读取 Cordis 仓库：${repository}" >&2
        echo "  CodeAgent 以 git 依赖引入 Cordis 的默认分支，请检查本次构建凭证对该仓库的读权限。" >&2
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
