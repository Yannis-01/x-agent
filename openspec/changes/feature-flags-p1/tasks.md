
## 1. 契约与进程运行时

文件 `crates/core/contracts/core-contracts/src/feature_flags.rs`（依据 `插件篇:662-671`、`插件篇:692-702`）、`crates/core/contracts/core-services/src/base/feature_flags.rs`（依据 `插件篇:629-752`、`插件篇:753-840`、`插件篇:867-903`）、`crates/core/contracts/core-contracts/src/identity.rs`、`crates/core/contracts/core-services/src/base/identity.rs`（依据 `系统规格:259-266`）、`crates/core/plugins/infrastructure/identity-and-credentials/src/enterprise.rs`、`crates/core/plugins/infrastructure/identity-and-credentials/src/plugin/account.rs`（依据 `系统规格:268-281`）、`crates/core/plugins/infrastructure/configuration-and-feature-flags/src/feature_flags.rs` 及其子模块 `state.rs`（依据 `插件篇:233-260`、`插件篇:692-752`）、`process.rs`（依据 `系统规格:252-258`、`插件篇:995-1035`）、`refresh.rs`（依据 `插件篇:440-453`、`系统规格:319-335`）、`apps/server/tests/feature_flags.rs`。

- [x] 1.1 Write tests for Core startup, account switch and evaluation chain — anchor: apps/server/tests/feature_flags.rs::feature_flags_follow_core_startup_and_account_changes
- [x] 1.2 Implement shared evaluation data types — anchor: crates/core/contracts/core-contracts/src/feature_flags.rs::FeatureEvaluation ← 插件篇:662-671::EvalResult
- [x] 1.3 Implement service slots and backend traits — anchor: crates/core/contracts/core-services/src/base/feature_flags.rs::FeatureFlagSdk ← 插件篇:629-671::FeatureFlagSDK
- [x] 1.4 Implement OverrideStore and AttributeStore traits — anchor: crates/core/contracts/core-services/src/base/feature_flags.rs::OverrideBackend ← 插件篇:692-752::OverrideStore
- [x] 1.5 Implement FeatureRegistry — anchor: crates/core/contracts/core-services/src/base/feature_flags.rs::FeatureRegistry ← 插件篇:867-883::FeatureRegistry
- [x] 1.6 Implement account identity and watch — anchor: crates/core/contracts/core-contracts/src/identity.rs::AccountIdentity ← 系统规格:259-266::功能特性 12
- [x] 1.7 Implement inherited enterprise identity — anchor: crates/core/plugins/infrastructure/identity-and-credentials/src/plugin/account.rs::AccountIdentityPlugin::inherited_identity ← 插件篇:1013-1014::w3Account/department
- [x] 1.8 Implement process runtime state and evaluation chain — anchor: crates/core/plugins/infrastructure/configuration-and-feature-flags/src/feature_flags/state.rs::FeatureFlags::evaluate ← 插件篇:233-260::评估优先级链
- [x] 1.9 Implement environment parsing and runtime attributes — anchor: crates/core/plugins/infrastructure/configuration-and-feature-flags/src/feature_flags/process.rs::config_from_process ← 系统规格:252-258::功能特性 11
- [x] 1.10 Implement refresh loop with account rebuild — anchor: crates/core/plugins/infrastructure/configuration-and-feature-flags/src/feature_flags/refresh.rs::run ← 插件篇:440-453::配置刷新与登录重建流程
- [x] 1.11 Bind FlagHubSDK client — anchor: crates/core/plugins/infrastructure/configuration-and-feature-flags/src/feature_flags/process.rs::Binding ← SDK 篇:10.6::SDK 主入口 API
- [x] 1.12 Write tests for startup polling configuration and account-gated publication — anchors: crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/feature_flag_process.rs, crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/flaghub_publication.rs
- [x] 1.13 Implement explicit polling configuration and guard SDK publication against account changes — anchors: crates/core/plugins/infrastructure/configuration-and-feature-flags/src/feature_flags/process.rs::config_from_process, crates/core/plugins/infrastructure/configuration-and-feature-flags/src/feature_flags/refresh.rs::run ← 系统规格:226–230,259–266

## 2. Cordis 插件与装配

文件: `crates/core/plugins/infrastructure/configuration-and-feature-flags/src/plugin/feature_flags.rs`（依据 `插件篇:14-30`、`插件篇:629-752`）、`crates/core/plugins/infrastructure/configuration-and-feature-flags/src/manager.rs`（依据 `系统规格:364`）、`crates/core/contracts/core-contracts/src/config/profile.rs`、`changes.rs`（依据 `插件篇:545-560`）、`crates/core/bootstrap/src/service/runtime_plugins.rs`、`crates/core/bootstrap/src/service.rs`（依据 `插件篇:841-856`）、`crates/core/bootstrap/src/service/hot_profile.rs`、`crates/core/contracts/core-sdk/src/profile_operator.rs`（依据 `插件篇:904-910`）、`crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs`、`apps/server/tests/local_service/hot_profile.rs`

- [x] 2.1 Write tests for Cordis lifecycle, overrides and attributes — anchor: crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs::evaluates_injected_and_published_overrides_before_cached_rules_and_defaults
- [x] 2.2 Write tests for polling, dispose and account retries — anchor: crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs::account_changes_retry_the_full_refresh_until_a_snapshot_is_confirmed
- [x] 2.3 Write tests for Profile hot update, clear and restart — anchor: apps/server/tests/local_service/hot_profile.rs::feature_flag_profile_updates_and_clears_survive_core_restart
- [x] 2.4 Implement plugin service publication — anchor: crates/core/plugins/infrastructure/configuration-and-feature-flags/src/plugin/feature_flags.rs::FeatureFlagsPlugin::apply ← 插件篇:14-30::模块形态
- [x] 2.5 Implement generation-gated backends — anchor: crates/core/plugins/infrastructure/configuration-and-feature-flags/src/plugin/feature_flags.rs::FeatureRuntime::active ← 插件篇:841-856::幂等与降级
- [x] 2.6 Implement Profile remote overrides — anchor: crates/core/plugins/infrastructure/configuration-and-feature-flags/src/plugin/feature_flags.rs::FeatureRuntime::profile_override ← 插件篇:545-560::配置响应 feature_flags
- [x] 2.7 Implement whole-map replace and hot update policy — anchor: crates/core/contracts/core-contracts/src/config/profile.rs::Profile::overlay ← 插件篇:545-560::配置响应 feature_flags
- [x] 2.8 Preserve accepted map across restart — anchor: crates/core/plugins/infrastructure/configuration-and-feature-flags/src/manager.rs::ConfigManager::startup_overlay ← 系统规格:364::US-07
- [x] 2.9 Mount plugin and expose identity publisher — anchor: crates/core/bootstrap/src/service/runtime_plugins.rs::mount ← 插件篇:841-856::init 入口
- [x] 2.10 Expose feature_flags in Profile status — anchor: crates/core/bootstrap/src/service/hot_profile.rs::view ← 插件篇:904-910::后台查询接口
- [x] 2.11 Write tests for identity attribute mutation, logout and collector unwind — anchor: crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 2.12 Implement shared attribute table semantics and collector isolation — anchor: crates/core/plugins/infrastructure/configuration-and-feature-flags/src/feature_flags/state.rs::FeatureFlags ← 插件篇:755–828::AttributeStore

## 3. Core 启动属性

文件 `crates/core/bootstrap/src/service/runtime_plugins.rs`、`crates/core/plugins/infrastructure/configuration-and-feature-flags/src/feature_flags/process.rs`、`apps/server/tests/feature_flags.rs`、`crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/feature_flag_process.rs`。

- [x] 3.1 Verify version targeting with a different product version — anchor: apps/server/tests/feature_flags.rs::feature_flags_follow_core_startup_and_account_changes
- [x] 3.2 Implement product-version selection in Core — anchor: crates/core/bootstrap/src/service/runtime_plugins.rs::mount ← 插件篇:1011::cli_version
- [x] 3.3 Verify Core launcher attribute mapping — anchor: crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/feature_flag_process.rs::client_type_maps_launcher_environment_for_core

## 4. 观测门控、SDK 依赖与文档

文件: `crates/core/bootstrap/src/observability.rs`（依据 `插件篇:1028`、`插件篇:925-930`）、`apps/server/tests/model_stream_signals/provider_metrics.rs`、根 `Cargo.toml` 和 `Cargo.lock`（依据 `SDK 篇:38-113`）、`docs/plugin-boundaries.md`、`docs/feature-flags-contract-audit.md`（依据 `插件篇:976-983`）

- [x] 4.1 Write test for OTLP traffic gate — anchor: apps/server/tests/model_stream_signals/provider_metrics.rs::flaghub_configuration_controls_otlp_on_the_normal_server_entry
- [x] 4.2 Implement traffic gate reading the flag — anchor: crates/core/bootstrap/src/observability.rs::TrafficGate::disabled ← 插件篇:1028::DISABLE_NONESSENTIAL_TRAFFIC
- [x] 4.3 引入独立 FlagHubSDK 仓固定提交 `eaa46c4cdf7422e4f9aca1294cb96881145f47f5` — anchor: Cargo.toml::codeagent-flaghub-sdk
- [x] 4.4 Document boundaries and contract audit — anchor: docs/feature-flags-contract-audit.md
- [x] 4.5 Write SDK regressions for explicit timeout, oversized 401, saved-group parity and a denied publication — anchor: 独立 FlagHubSDK 仓 tests/
- [x] 4.6 Implement SDK fixes at the standalone source and pin the fixed revision in Core — anchor: Cargo.lock::codeagent-flaghub-sdk ← SDK 篇:484–499,664–693,1254
