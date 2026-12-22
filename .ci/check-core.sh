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

# AgentDesign is the authority the architecture gates cite. CI has no sibling
# checkout, so materialize the pinned commit (scripts/design.lock) and point the
# gates at it; without this the design-authority and spec-traceability gates
# silently skip their drift checks.
#
# The Jenkins sandbox currently has neither an ssh binary nor an HTTPS credential
# for AgentDesign (Cargo's [cargo-git] cache only covers Cordis/Contracts), so a
# failed checkout degrades to a loud warning instead of a build failure. Set
# REQUIRE_DESIGN_ROOT=1 once the platform provisions access to make it blocking.
# stderr is inherited directly (no shared temp file) so concurrent builds
# cannot overwrite each other's diagnostics.
if design_root="$(python3 -B scripts/checkout_design.py)"; then
    export CODEAGENT_DESIGN_ROOT="${design_root}"
elif [[ "${REQUIRE_DESIGN_ROOT:-0}" == "1" ]]; then
    echo "✖ 无法检出 scripts/design.lock 锁定的 AgentDesign 提交（REQUIRE_DESIGN_ROOT=1）" >&2
    exit 1
else
    echo "⚠ 设计仓检出失败，design-authority 与 spec-traceability 门禁将跳过规格漂移检查。" >&2
    echo "  平台为 AgentDesign 配置凭据后设置 REQUIRE_DESIGN_ROOT=1 以恢复阻断。" >&2
fi

# SSOT and public-boundary checks must fail the build before compiling.
python3 -B scripts/check_ssot_layout.py
echo "检查插件目录是否与 contracts/core-plugins.json 同步"
python3 -B scripts/generate_core_plugin_catalog.py --check
python3 -B scripts/check_plugin_boundaries.py
python3 -B scripts/check_test_layout.py
# 架构原则门禁：以 Cargo.lock 锁定的契约提交为准核对 A-CORE 约束，代码或契约演进都必须在此受审。
python3 -B scripts/check_architecture_principles.py --report tmp/ci/arch-gate-report.json
# 层级矩阵与工程目标（开发视图 §7/§13/§14）：存量差距逐条登记，新违规与失效登记都阻断。
python3 -B scripts/check_architecture_constraints.py --report tmp/ci/arch-constraints-report.json
# 通用领域纯净性（开发视图 §13/§14.4、A-CORE-10/12）。
python3 -B scripts/check_domain_purity.py --report tmp/ci/domain-purity-report.json
# 规模与内聚棘轮：crate 行数/孤岛数只减不增，增长须评审；新 crate 须登记。
# 预合并工作区（存在 MERGE_HEAD）下，目标分支已带来的增长/登记视为已受审，只拦截本 PR 新增部分。
# 每次运行同时输出相对 scripts/architecture_snapshot.json 的 [trend] 增减（仅提示，不影响退出码），
# 让基线余量内的增长也可见；主干上用 --snapshot 刷新快照并提交。
python3 -B scripts/check_architecture_ratchet.py --report tmp/ci/arch-ratchet-report.json
# 跨插件 Service 依赖棘轮（逻辑视图 插件依赖关系）：新增必需/可选依赖须评审。
python3 -B scripts/check_service_dependencies.py --report tmp/ci/service-deps-report.json
# 设计权威页存在性与关键条款（checklist design-authority）。
python3 -B scripts/check_design_authority.py --report tmp/ci/design-authority-report.json
# 产品实现来源 SBOM 追溯（checklist 企业来源校验）。
python3 -B scripts/check_sbom_provenance.py --report tmp/ci/sbom-report.json
# 规格条款→验收测试追溯（system_spec AgentKernel AK-F/UC-AK）：必须验收条款须有测试覆盖。
# 门禁脚本自身的单测（GitCode 也跑，避免只跑脚本不跑夹具）。
python3 -B -m unittest discover -s scripts/tests -p test_spec_test_traceability.py
python3 -B -m unittest discover -s scripts/tests -p test_architecture_constraints.py
python3 -B -m unittest discover -s scripts/tests -p test_architecture_ratchet.py
python3 -B -m unittest discover -s scripts/tests -p test_check_architecture_principles.py
python3 -B scripts/check_spec_test_traceability.py --report tmp/ci/spec-trace-report.json
# 产品定义（蓝区/绿区）声明与自检。
python3 -B scripts/check_product_definition.py contracts/product-definitions/codeagent.blue.toml
python3 -B scripts/check_product_definition.py contracts/product-definitions/codeagent.green.toml
