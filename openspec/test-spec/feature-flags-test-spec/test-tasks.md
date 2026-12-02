# 特性开关 P1 测试任务

一个测试可以覆盖多个场景。勾选表示已实现相应测试。以 `FlagHubSDK@` 开头的路径位于团队仓 `rit-cac/CodeAgent-Flaghub-SDK` 对应的发布标签。

## 1. evaluation

- [x] 1.1 evaluates_injected_and_published_overrides_before_cached_rules_and_defaults(场景S-evaluation-1,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 1.2 evaluates_injected_and_published_overrides_before_cached_rules_and_defaults(场景S-evaluation-2,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 1.3 evaluates_injected_and_published_overrides_before_cached_rules_and_defaults(场景S-overrides-1,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 1.4 evaluates_injected_and_published_overrides_before_cached_rules_and_defaults(场景S-defaults-1,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 1.5 evaluates_injected_and_published_overrides_before_cached_rules_and_defaults(场景S-attributes-1,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 1.6 attribute_mutations_and_collectors_share_a_value_table(场景S-attributes-2,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 1.7 attribute_collectors_isolate_panics_in_snapshots_and_evaluations(场景S-attributes-3,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 1.8 evaluates_injected_and_published_overrides_before_cached_rules_and_defaults(场景S-attributes-neg-1,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 1.9 invalid_process_overrides_fall_back_to_remote_defaults(场景S-overrides-neg-1,e2e)— apps/server/tests/feature_flags.rs
- [x] 1.10 malformed_remote_value_does_not_enable_a_registered_flag(场景S-evaluation-neg-1,unit)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/unit/feature_flags/tests.rs
- [x] 1.11 unsupported_saved_groups_do_not_match_but_missing_groups_still_do(场景S-saved_group-neg-1,integration)— FlagHubSDK@v0.1.4/tests/e2e_saved_group.rs
- [x] 1.12 batch_attribute_update_replaces_and_deletes_only_the_specified_keys(场景S-attributes-4,integration)— FlagHubSDK@v0.1.4/tests/sdk.rs
- [x] 1.13 remote_evaluations_preserve_typed_values_sources_and_experiment_metadata(场景S-evaluation-3,unit)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/unit/feature_flags/tests.rs
- [x] 1.14 feature_flags_start_core_with_project_key_and_no_login(场景S-attributes-neg-2,e2e)— apps/server/tests/feature_flags.rs

## 2. refresh-lifecycle

- [x] 2.1 feature_flags_start_core_with_project_key_and_no_login(场景S-warm_refresh-1,e2e)— apps/server/tests/feature_flags.rs
- [x] 2.2 feature_flags_start_core_with_project_key_and_no_login(场景S-project_key-1,e2e)— apps/server/tests/feature_flags.rs
- [x] 2.3 core_without_project_key_ignores_inherited_login_token(场景S-project_key-neg-1,e2e)— apps/server/tests/feature_flags.rs
- [x] 2.4 refresh_uses_only_the_project_key(场景S-project_key-1,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/project_key_refresh.rs
- [x] 2.5 without_a_project_key_uses_the_cache_without_network_requests(场景S-project_key-neg-1,unit)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/unit/feature_flags/tests.rs
- [x] 2.6 polling_is_opt_in_and_explicit_host_interval_takes_precedence(场景S-polling-1,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/feature_flag_process.rs
- [x] 2.7 optional_fixed_interval_polls_and_dispose_cancels_pending_io(场景S-polling-2,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 2.8 flaghub_configuration_controls_otlp_on_the_normal_server_entry(场景S-telemetry-1,e2e)— apps/server/tests/model_stream_signals/provider_metrics.rs
- [x] 2.9 configured_timeout_can_exceed_the_default(场景S-http_timeout-1,integration)— FlagHubSDK@v0.1.4/tests/feature_flag_api.rs
- [x] 2.10 denying_publication_preserves_the_memory_and_disk_snapshot(场景S-publication-neg-1,integration)— FlagHubSDK@v0.1.4/tests/feature_flag_api.rs
- [x] 2.11 unauthorized_status_takes_precedence_over_the_response_body_limit(场景S-http_body-neg-1,integration)— FlagHubSDK@v0.1.4/tests/feature_flag_api.rs
- [x] 2.12 oversized_configuration_bodies_are_rejected_as_unavailable(场景S-http_body-neg-2,integration)— FlagHubSDK@v0.1.4/tests/feature_flag_api.rs
- [x] 2.13 optional_fixed_interval_polls_and_dispose_cancels_pending_io(场景S-polling-neg-1,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 2.14 empty_cached_snapshot_still_fetches_the_same_version(场景S-warm_refresh-2,integration)— FlagHubSDK@v0.1.4/tests/feature_flag_api.rs
- [x] 2.15 retained_services_reject_reads_and_writes_after_disposal(场景S-polling-neg-1,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 2.16 feature_flags_start_core_with_project_key_and_no_login(场景S-product_version-1,e2e)— apps/server/tests/feature_flags.rs （分别按包版本和注入版本构建）
- [x] 2.17 client_type_maps_launcher_environment_for_core(场景S-launcher_type-1,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/feature_flag_process.rs
- [x] 2.18 otlp_gate_requires_live_flags_until_the_shutdown_decision_is_frozen(场景S-telemetry-2,unit)— crates/core/bootstrap/tests/unit/observability/tests.rs

## 3. profile-overrides

- [x] 3.1 feature_flag_profile_updates_and_clears_survive_core_restart(场景S-profile_replace-1,e2e)— apps/server/tests/local_service/hot_profile.rs
- [x] 3.2 feature_flag_profile_updates_and_clears_survive_core_restart(场景S-profile_restart-1,e2e)— apps/server/tests/local_service/hot_profile.rs
- [x] 3.3 feature_flag_profile_updates_and_clears_survive_core_restart(场景S-profile_replace-neg-1,e2e)— apps/server/tests/local_service/hot_profile.rs
- [x] 3.4 profile_operator_confirms_the_original_command_and_pins_the_listener(场景S-profile_status-1,integration)— crates/core/contracts/core-sdk/tests/transport_contract/profile_operator.rs
