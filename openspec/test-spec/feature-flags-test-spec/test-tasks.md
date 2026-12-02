# 特性开关 P1 测试任务

一个测试可以覆盖多个场景。勾选表示该测试已在本轮复核中通过。

## 1. evaluation

- [x] 1.1 feature_flags_follow_core_startup_and_account_changes(场景S-evaluation-1,e2e)— apps/server/tests/feature_flags.rs
- [x] 1.2 evaluates_injected_and_published_overrides_before_cached_rules_and_defaults(场景S-evaluation-2,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 1.3 evaluates_injected_and_published_overrides_before_cached_rules_and_defaults(场景S-overrides-1,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 1.4 evaluates_injected_and_published_overrides_before_cached_rules_and_defaults(场景S-defaults-1,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 1.5 evaluates_injected_and_published_overrides_before_cached_rules_and_defaults(场景S-attributes-1,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 1.6 attribute_mutations_and_account_changes_share_a_value_table(场景S-attributes-2,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 1.7 attribute_collectors_isolate_panics_in_snapshots_and_evaluations(场景S-attributes-3,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 1.8 evaluates_injected_and_published_overrides_before_cached_rules_and_defaults(场景S-attributes-neg-1,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 1.9 invalid_process_overrides_fall_back_to_remote_defaults(场景S-overrides-neg-1,e2e)— apps/server/tests/feature_flags.rs
- [x] 1.10 malformed_remote_value_does_not_enable_a_registered_flag(场景S-evaluation-neg-1,integration)— crates/common/feature-flag-runtime/tests/evaluation.rs
- [x] 1.11 unsupported_saved_groups_do_not_match_but_missing_groups_still_do(场景S-saved_group-neg-1,integration)— crates/common/flaghub-sdk/tests/e2e_saved_group.rs
- [x] 1.12 batch_attribute_update_replaces_and_deletes_only_the_specified_keys(场景S-attributes-4,integration)— crates/common/flaghub-sdk/tests/sdk.rs
- [x] 1.13 remote_evaluations_preserve_typed_values_sources_and_experiment_metadata(场景S-evaluation-1,integration)— crates/common/feature-flag-runtime/tests/evaluation.rs

## 2. refresh-lifecycle

- [x] 2.1 feature_flags_follow_core_startup_and_account_changes(场景S-warm_refresh-1,e2e)— apps/server/tests/feature_flags.rs
- [x] 2.2 feature_flags_follow_core_startup_and_account_changes(场景S-account_switch-1,e2e)— apps/server/tests/feature_flags.rs
- [x] 2.3 account_changes_retry_the_full_refresh_until_a_snapshot_is_confirmed(场景S-account_switch-2,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 2.4 polling_is_opt_in_and_explicit_host_interval_takes_precedence(场景S-polling-1,integration)— crates/common/feature-flag-runtime/tests/process.rs
- [x] 2.5 optional_fixed_interval_polls_and_dispose_cancels_pending_io(场景S-polling-2,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 2.6 flaghub_configuration_controls_otlp_on_the_normal_server_entry(场景S-telemetry-1,e2e)— apps/server/tests/model_stream_signals/provider_metrics.rs
- [x] 2.7 configured_timeout_can_exceed_the_default(场景S-http_timeout-1,integration)— crates/common/flaghub-sdk/tests/feature_flag_api.rs
- [x] 2.8 denying_publication_preserves_the_memory_and_disk_snapshot(场景S-account_switch-neg-1,integration)— crates/common/flaghub-sdk/tests/feature_flag_api.rs
- [x] 2.9 feature_flags_follow_core_startup_and_account_changes(场景S-polling-neg-1,e2e)— apps/server/tests/feature_flags.rs
- [x] 2.10 unauthorized_status_takes_precedence_over_the_response_body_limit(场景S-http_body-neg-1,integration)— crates/common/flaghub-sdk/tests/feature_flag_api.rs
- [x] 2.11 oversized_configuration_bodies_are_rejected_as_unavailable(场景S-http_body-neg-2,integration)— crates/common/flaghub-sdk/tests/feature_flag_api.rs
- [x] 2.12 optional_fixed_interval_polls_and_dispose_cancels_pending_io(场景S-polling-neg-1,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs
- [x] 2.13 stale_account_cannot_publish_a_valid_flaghub_response(场景S-account_switch-neg-1,integration)— crates/common/feature-flag-runtime/tests/publication.rs
- [x] 2.14 empty_cached_snapshot_still_fetches_the_same_version(场景S-warm_refresh-2,integration)— crates/common/flaghub-sdk/tests/feature_flag_api.rs
- [x] 2.15 retained_services_reject_reads_and_writes_after_disposal(场景S-polling-neg-1,integration)— crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/plugin/feature_flags.rs

## 3. profile-overrides

- [x] 3.1 feature_flag_profile_updates_and_clears_survive_core_restart(场景S-profile_replace-1,e2e)— apps/server/tests/local_service/hot_profile.rs
- [x] 3.2 feature_flag_profile_updates_and_clears_survive_core_restart(场景S-profile_restart-1,e2e)— apps/server/tests/local_service/hot_profile.rs
- [x] 3.3 feature_flag_profile_updates_and_clears_survive_core_restart(场景S-profile_replace-neg-1,e2e)— apps/server/tests/local_service/hot_profile.rs
- [x] 3.4 profile_operator_confirms_the_original_command_and_pins_the_listener(场景S-profile_status-1,integration)— crates/core/contracts/core-sdk/tests/transport_contract/profile_operator.rs

## 4. client-runtime

- [x] 4.1 feature_flags_follow_core_startup_and_account_changes(场景S-product_version-1,e2e)— apps/server/tests/feature_flags.rs （分别按包版本和注入版本构建）
- [x] 4.2 terminal_and_core_refresh_independently_and_share_the_disk_cache(场景S-process_reuse-1,e2e)— clients/tui/tests/loopback/feature_flags.rs
- [x] 4.3 terminal_and_core_refresh_independently_and_share_the_disk_cache(场景S-shared_cache-1,e2e)— clients/tui/tests/loopback/feature_flags.rs
- [x] 4.4 headless_command_finishes_while_flaghub_refresh_is_pending(场景S-startup-neg-1,e2e)— crates/core/contracts/core-sdk/tests/loopback/feature_flags.rs
- [x] 4.5 client_type_maps_launcher_environment_and_host_defaults(场景S-launcher_type-1,integration)— crates/common/feature-flag-runtime/tests/process.rs
