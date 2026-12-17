# Tasks

权威源别名与 design.md 一致：`MM`、`MS`、`MR` = `C:\Users\Yangchenyu\Desktop\out\memory\lightweight_memory_monitor\1215\` 下的 `lightweight_memory_monitor.md`、`lightweight_memory_monitor\memory_sampling.md`、`lightweight_memory_monitor\metric_registration.md`；`CV` = `openspec/changes/observability-current-values-p1/design.md`；`ENV` = `crates/core/plugins/infrastructure/environment-management/README.md`。契约仓路径前缀 `CC` = `D:\Projects\CodeAgentContracts\crates\observability-service-contracts`，新契约 crate 位于 `D:\Projects\CodeAgentContracts\crates\lightweight-memory-monitor-contracts`；插件 crate 路径前缀 `PL` = `crates/core/plugins/observability/lightweight-memory-monitor`；`OS` = `crates/core/plugins/observability/observability-service`。写入契约仓目录前需用户批准跨仓操作。

## 1. 契约 crate 与注册表登记（CodeAgentContracts）

文件: `D:\Projects\CodeAgentContracts\Cargo.toml`、`D:\Projects\CodeAgentContracts\CHANGELOG.md`、`D:\Projects\CodeAgentContracts\crates\lightweight-memory-monitor-contracts\Cargo.toml`、`D:\Projects\CodeAgentContracts\crates\lightweight-memory-monitor-contracts\src\lib.rs`、`D:\Projects\CodeAgentContracts\crates\lightweight-memory-monitor-contracts\src\sampling.rs`（依据 `MS:235-283`）、`D:\Projects\CodeAgentContracts\crates\lightweight-memory-monitor-contracts\src\services\mod.rs`、`D:\Projects\CodeAgentContracts\crates\lightweight-memory-monitor-contracts\src\services\memory_sampling.rs`（依据 `MM:74-89`）、`D:\Projects\CodeAgentContracts\crates\lightweight-memory-monitor-contracts\tests\contract.rs`、`D:\Projects\CodeAgentContracts\contracts\registry\metrics.json`（依据 `MR:219-227`）、`D:\Projects\CodeAgentContracts\contracts\registry\attributes.json`（依据 `MR:229-236`）、`CC\src\registry\generated.rs`、`CC\tests\registry.rs`

- [x] 1.1 Write tests for `MemorySamplingService::NAME` and content-free `ReadError` display — anchor: D:\Projects\CodeAgentContracts\crates\lightweight-memory-monitor-contracts\tests\contract.rs::service_name_is_stable
- [x] 1.2 Implement sample types `MemorySample`、`LifecycleSample`、`LifecycleTrigger`、`SelfMemory`、`HostMemory`、`SampleRange`、`ReadError` — anchor: D:\Projects\CodeAgentContracts\crates\lightweight-memory-monitor-contracts\src\sampling.rs::MemorySample ← MS::§5 数据模型设计
- [x] 1.3 Implement the `MemorySampling` trait and the `MemorySamplingService` slot — anchor: D:\Projects\CodeAgentContracts\crates\lightweight-memory-monitor-contracts\src\services\memory_sampling.rs::MemorySamplingService ← MM::§2.1 codeagent.observability.lightweightmemory
- [x] 1.4 Register the crate as a workspace member and add the CHANGELOG entry for the new crate and registry 1.1 — anchor: D:\Projects\CodeAgentContracts\Cargo.toml
- [x] 1.5 Rewrite the registry tests for the new state (`sdv_registry_registers_seven_memory_gauges`、`sdv_registry_registers_four_dimension_attributes`、`sdv_generated_version_and_other_value`、`sdv_metric_id_resolves_memory_definitions`、`sdv_attribute_id_covers_four_attributes`, replacing the three initial-state tests while keeping `sdv_metric_id_resolves_subscriber_error_definition` and `sdv_metric_id_resolves_schema_violation_definition`) and confirm they fail before 1.6 — anchor: CC\tests\registry.rs::sdv_registry_registers_seven_memory_gauges
- [x] 1.6 Register the four dimension attributes in `attributes.json` and the seven Observable Gauges in `metrics.json`, bumping both versions to `1.1` — anchor: D:\Projects\CodeAgentContracts\contracts\registry\metrics.json ← MR::§5.4 指标与属性登记
- [x] 1.7 Regenerate the identifiers with `OBSERVABILITY_REGISTRY_WRITE=1 cargo test -p observability-service-contracts --test registry`, rerun the same test without the variable, and run the crate's tests — anchor: CC\src\registry\generated.rs

## 2. Core 接入：workspace、清单与 crate 骨架

文件: `Cargo.toml`、`contracts/core-plugins.json`、`crates/core/contracts/core-plugin-catalog/src/lib.rs`、`docs/plugin-boundaries.md`、`PL\Cargo.toml`、`PL\src\lib.rs`、`PL\tests\catalog.rs`

- [x] 2.1 Add the plugin directory as a workspace member and `lightweight-memory-monitor-contracts` as a git dependency of the contracts repository; add the crate to the temporary `[patch]` block with the `target/local-package` path — anchor: Cargo.toml
- [x] 2.2 Add the `lightweight_memory_monitor` entry to `contracts/core-plugins.json`, regenerate the catalog with `python -B scripts/generate_core_plugin_catalog.py`, and confirm `--check` passes — anchor: contracts/core-plugins.json
- [x] 2.3 Add the `observability` domain row for the plugin to `docs/plugin-boundaries.md` — anchor: docs/plugin-boundaries.md
- [x] 2.4 Create the plugin crate manifest with `package.metadata.codeagent`, platform dependencies, `environment-management-contracts`, and test dependencies (`opentelemetry`、`opentelemetry_sdk`、`codeagent-plugin-observability-service`、`codeagent-plugin-environment-management` with `test-support`、`core-runtime-services`), and the crate root with `#![warn(missing_docs)]` — anchor: PL\Cargo.toml
- [x] 2.5 Write the catalog registration test and confirm it passes only after 2.2 — anchor: PL\tests\catalog.rs::sdv_descriptor_is_delivered_in_observability_domain

## 3. 平台读取器

文件: `PL\src\collector\reader.rs`（依据 `MS:193-212`）、`PL\src\platform\mod.rs`、`PL\src\platform\procfs.rs`、`PL\src\platform\linux.rs`、`PL\src\platform\windows.rs`、`PL\src\platform\macos.rs`（依据 `MS:107-118`）、`PL\tests\unit\platform\tests.rs`、`PL\tests\platform.rs`

- [x] 3.1 Write tests for the procfs parsers and the Linux page-fault total (`ut_parse_status_extracts_kb_fields`、`ut_linux_fault_total_is_the_sum_of_parts`) — anchor: PL\tests\unit\platform\tests.rs::ut_parse_status_extracts_kb_fields
- [x] 3.2 Implement `parse_status`、`parse_stat`、`parse_meminfo`、`parse_btime` — anchor: PL\src\platform\procfs.rs::parse_status ← MS::§3.1 各平台的取值来源
- [x] 3.3 Implement the `SelfMemoryReader` and `HostMemoryReader` traits — anchor: PL\src\collector\reader.rs::SelfMemoryReader ← MS::§4 类或组件设计
- [x] 3.4 Implement `LinuxSelfReader` and `LinuxHostReader` — anchor: PL\src\platform\linux.rs::LinuxSelfReader::read ← MS::§3.1 各平台的取值来源
- [x] 3.5 Implement `WindowsSelfReader` and `WindowsHostReader` — anchor: PL\src\platform\windows.rs::WindowsSelfReader::read ← MS::§3.1 各平台的取值来源
- [x] 3.6 Implement `MacSelfReader` and `MacHostReader` with reviewed `extern "C"` declarations — anchor: PL\src\platform\macos.rs::MacSelfReader::read ← MS::§3.1 各平台的取值来源
- [x] 3.7 Implement the platform dispatch and the `#[cfg(test)]` reader counter — anchor: PL\src\platform\mod.rs::self_memory_reader
- [x] 3.8 Write the platform component tests gated by `target_os` — anchor: PL\tests\platform.rs::sdv_windows_readers_return_plausible_values

## 4. 采集器与样本存储

文件: `PL\src\collector.rs`（依据 `MS:74-101`、`MS:126-135`）、`PL\src\store\cell.rs`（依据 `MS:122-124`、`MR:121-127`）、`PL\src\store.rs`（依据 `MS:122-124`、`MR:121-127`）、`PL\tests\unit\collector\tests.rs`、`PL\tests\unit\store\tests.rs`、`PL\tests\sampling_service.rs`

- [x] 4.1 Write tests for `MemoryCollector` (`ut_collect_marks_missing_items_incomplete`、`ut_collect_skips_host_when_disabled`、`ut_values_above_limit_are_absent`、`ut_zero_and_max_values_follow_the_limit`、`ut_items_after_deadline_are_absent`、`ut_zero_deadline_leaves_every_item_absent`、`ut_lifecycle_uptime_absent_when_start_unknown_or_in_future`) — anchor: PL\tests\unit\collector\tests.rs::ut_collect_marks_missing_items_incomplete
- [x] 4.2 Implement `MemoryCollector::collect` — anchor: PL\src\collector.rs::MemoryCollector::collect ← MS::§3 关键实现逻辑
- [x] 4.3 Implement `MemoryCollector::collect_lifecycle` — anchor: PL\src\collector.rs::MemoryCollector::collect_lifecycle ← MS::§3 关键实现逻辑（启动边界点与退出边界点）
- [x] 4.4 Implement `plausible_bytes` — anchor: PL\src\collector.rs::plausible_bytes ← MS::§3.3 异常处理
- [x] 4.5 Write tests for the seqlock cells and the store (`ut_latest_returns_highest_sequence`、`ut_recent_filters_by_range_and_sorts`、`ut_recent_rejects_inverted_range_as_empty`、`ut_ring_overwrites_oldest_beyond_capacity`、`ut_seq_saturates_at_max`、`ut_pending_boundary_is_cleared_only_by_the_callback`) — anchor: PL\tests\unit\store\tests.rs::ut_latest_returns_highest_sequence
- [x] 4.6 Implement `SampleCell` and `LifecycleCell` including the pending-export flag — anchor: PL\src\store\cell.rs::SampleCell ← MS::§3.2 关键规则（样本存储）
- [x] 4.7 Implement `MemorySampleStore` and `SampleWriter` including `mark_collected` and `shutdown_exported` — anchor: PL\src\store.rs::MemorySampleStore::recent ← MS::§3.2 关键规则（样本存储）
- [x] 4.8 Write the public store tests (`sdv_latest_is_empty_before_any_sample`、`sdv_latest_returns_highest_sequence`、`sdv_recent_returns_samples_inside_range_in_sequence_order`、`sdv_recent_rejects_inverted_range_as_empty`、`sdv_recent_range_is_start_inclusive_end_exclusive`、`sdv_lifecycle_is_empty_until_collected`、`sdv_history_keeps_only_the_latest_120_samples`) — anchor: PL\tests\sampling_service.rs::sdv_recent_returns_samples_inside_range_in_sequence_order

## 5. 指标登记与导出

文件: `PL\src\plugin\metrics.rs`（依据 `MR:109-127`、`MR:142-172`）、`PL\tests\unit\plugin\metrics\tests.rs`（依据 `MR:247-274`）、`PL\tests\support\meter.rs`、`PL\tests\export.rs`

- [x] 5.1 Write tests for the metric callbacks (`ut_missing_sample_fields_produce_no_points`、`ut_fault_total_is_exported_as_one_point`、`ut_role_follows_the_launch_mode`、`ut_boundary_points_are_submitted_until_consumed`) — anchor: PL\tests\unit\plugin\metrics\tests.rs::ut_missing_sample_fields_produce_no_points
- [x] 5.2 Implement the dimension tables, `role_for`, and the seven registrations — anchor: PL\src\plugin\metrics.rs::MetricsRegistrar::register ← MR::§4 类或组件设计
- [x] 5.3 Implement the periodic callbacks R1–R3 — anchor: PL\src\plugin\metrics.rs::observe_periodic ← MR::§3.1 指标回调
- [x] 5.4 Implement the lifecycle callbacks R4–R7 with export-once semantics — anchor: PL\src\plugin\metrics.rs::observe_lifecycle ← MR::§3.3 边界点的导出
- [x] 5.5 Add the manual-reader meter fixture for tests — anchor: PL\tests\support\meter.rs::MeterFixture
- [x] 5.6 Write the export tests (`sdv_sampling_enables_seven_gauge_registrations`、`sdv_disabled_sampling_registers_no_metric`、`sdv_periodic_points_follow_the_platform_table`、`sdv_exported_role_is_headless_for_non_interactive_cli`、`sdv_no_points_before_the_first_sample`、`sdv_startup_boundary_is_exported_once`、`sdv_shutdown_boundary_is_exported_before_retirement`、`sdv_retirement_does_not_wait_without_export_meter`、`sdv_registrations_are_revoked_on_retirement`) — anchor: PL\tests\export.rs::sdv_sampling_enables_seven_gauge_registrations

## 6. 插件装配、配置、定时任务与服务发布

文件: `PL\src\env_access.rs`（依据 `crates/core/plugins/context-management/session-management/src/env_access.rs:1-17`）、`PL\src\plugin\config.rs`（依据 `MM:135-145`、`ENV:21-43`）、`PL\src\plugin\counter.rs`（依据 `MS:124`）、`PL\src\plugin\task.rs`（依据 `MS:97-101`、`MS:132`、`MR:121-127`）、`PL\src\plugin\service.rs`（依据 `MM:74-89`）、`PL\src\descriptor.rs`、`PL\src\plugin\factory.rs`、`PL\src\plugin.rs`（依据 `MM:114-122`）、`PL\tests\unit\plugin\config\tests.rs`、`PL\tests\unit\plugin\counter\tests.rs`、`PL\tests\unit\plugin\task\tests.rs`、`PL\tests\unit\plugin\tests.rs`、`crates\core\bootstrap\Cargo.toml`、`crates\core\bootstrap\src\service\runtime_plugins.rs`

- [x] 6.1 Write tests for `MemoryMonitorConfig` (`ut_default_config_matches_design`、`ut_switch_values_are_parsed_strictly`、`ut_interval_variable_boundaries_are_accepted`) — anchor: PL\tests\unit\plugin\config\tests.rs::ut_default_config_matches_design
- [x] 6.2 Implement `MemoryMonitorConfig` with the design defaults, `parse_switch`、`parse_interval_seconds` and interval validation — anchor: PL\src\plugin\config.rs::MemoryMonitorConfig::validate ← MM::§6.2 挂载配置
- [x] 6.3 Declare the three environment variables in `src/env_access.rs` and implement `MemoryMonitorConfig::from_environment` — anchor: PL\src\env_access.rs::ENVIRONMENT ← ENV::内置组件的同步构造函数
- [x] 6.4 Write tests for `ActiveSessionCounter` (`ut_count_is_absent_without_query_service`、`ut_count_equals_unfinished_session_operations`、`ut_query_error_is_absent`) — anchor: PL\tests\unit\plugin\counter\tests.rs::ut_count_is_absent_without_query_service
- [x] 6.5 Implement `ActiveSessionCounter` and `is_session_operation` — anchor: PL\src\plugin\counter.rs::ActiveSessionCounter::count ← MS::§3.2 关键规则（活跃会话数）
- [x] 6.6 Write tests for the sampling loop, boundary collection and the retirement wait (`ut_single_panic_is_rebuilt`、`ut_second_panic_disables_sampling`、`ut_boundary_panic_leaves_boundary_absent`、`ut_wait_for_export_gives_up_at_the_limit`) — anchor: PL\tests\unit\plugin\task\tests.rs::ut_single_panic_is_rebuilt
- [x] 6.7 Implement `run_sampling_loop` — anchor: PL\src\plugin\task.rs::run_sampling_loop ← MS::§3.3 异常处理（定时任务 panic）
- [x] 6.8 Implement `collect_boundary` — anchor: PL\src\plugin\task.rs::collect_boundary ← MS::§3 关键实现逻辑（退出边界点）
- [x] 6.9 Implement `wait_for_export` — anchor: PL\src\plugin\task.rs::wait_for_export ← MR::§3.3 边界点的导出
- [x] 6.10 Implement the `MemorySampling` read view — anchor: PL\src\plugin\service.rs::StoreView ← MM::§2.1 codeagent.observability.lightweightmemory
- [x] 6.11 Implement `DESCRIPTOR`、`Factory` and the plugin entry with the dependency declaration, environment-based configuration, the activation order (boundary, registrations, service, task) and the retirement order — anchor: PL\src\plugin.rs::LightweightMemoryMonitorPlugin::apply ← MM::§6 装配与生命周期
- [x] 6.12 Write `ut_disabled_sampling_never_constructs_a_reader`, mounting the real plugin with the default config inside the crate's unit tests — anchor: PL\tests\unit\plugin\tests.rs::ut_disabled_sampling_never_constructs_a_reader
- [x] 6.13 Add the bootstrap dependency and mount the plugin with the default config at the end of the runtime plugin chain — anchor: crates/core/bootstrap/src/service/runtime_plugins.rs

## 7. 集成测试、交接用例与收尾验证

文件: `PL\tests\contract.rs`、`PL\tests\plugin.rs`、`PL\tests\plugin\memory_sampling.rs`、`PL\tests\config_environment.rs`、`PL\tests\support\mod.rs`、`OS\tests\current_values.rs`

- [x] 7.1 Write the factory contract test (`sdv_factory_rejects_component_from_another_logical_owner`) — anchor: PL\tests\contract.rs::sdv_factory_rejects_component_from_another_logical_owner
- [x] 7.2 Write the plugin lifecycle tests (`sdv_disabled_sampling_publishes_empty_service_without_reading`、`sdv_enabled_sampling_publishes_startup_boundary_and_periodic_samples`、`sdv_host_memory_can_be_disabled`、`sdv_retirement_collects_shutdown_boundary_once_and_rejects_queries`、`sdv_remount_uses_a_fresh_store`、`sdv_rejected_registration_fails_activation`) — anchor: PL\tests\plugin\memory_sampling.rs::sdv_disabled_sampling_publishes_empty_service_without_reading
- [x] 7.3 Write the interval boundary tests through `Plugin::prepare` (`sdv_interval_boundaries_are_accepted`、`sdv_interval_below_one_second_is_rejected`、`sdv_interval_above_sixty_seconds_is_rejected`) — anchor: PL\tests\plugin\memory_sampling.rs::sdv_interval_boundaries_are_accepted
- [x] 7.4 Write the environment-variable tests against the real environment plugin, writing process-local temporary values through the environment writer (`sdv_sampling_switch_enables_sampling`、`sdv_interval_variable_controls_the_period`、`sdv_host_memory_variable_enables_host_read`、`sdv_invalid_interval_variable_fails_activation`、`sdv_invalid_switch_variable_fails_activation`) — anchor: PL\tests\config_environment.rs::sdv_sampling_switch_enables_sampling
- [x] 7.5 Add the handoff case `sdv_observable_gauge_registers_exports_and_revokes` for the first real Observable entry to the observability-service public tests — anchor: OS\tests\current_values.rs::sdv_observable_gauge_registers_exports_and_revokes ← CV::Open Questions
- [x] 7.6 Run `cargo test -p codeagent-plugin-lightweight-memory-monitor`, `cargo test -p codeagent-plugin-observability-service --test current_values`, and `python -B scripts/check_test_layout.py`; record that the Windows component and export tests ran and the Linux/macOS branches only compiled — anchor: PL\Cargo.toml
- [ ] 7.7 After the contracts change is merged, remove the temporary `[patch]`, run `cargo update -p lightweight-memory-monitor-contracts -p observability-service-contracts`, then `cargo check --workspace --all-targets --locked` and `python -B scripts/check_plugin_boundaries.py` — anchor: Cargo.toml
