//! 配置加载链：settings.json → 本地 .cac.json → 云端 → 默认值的逐字段覆盖，以及各层 JSON 的
//! 宽容解析（包装键、驼峰/下划线、类型不符视为未声明）。

use super::*;

use context_management_contracts::context::context_dtb::DynamicTurnConfig;
use serde_json::json;

#[test]
fn defaults_match_the_documented_values() {
    let defaults = DynamicTurnConfig::default();
    assert!(!defaults.enabled);
    assert_eq!(defaults.initial_budget, 25_u32);
    assert_eq!(defaults.additional_budget, 100_u32);
}

#[test]
fn chain_is_ordered_from_the_highest_priority() {
    assert_eq!(
        ConfigLayer::CHAIN,
        [
            ConfigLayer::Settings,
            ConfigLayer::LocalCache,
            ConfigLayer::Cloud,
            ConfigLayer::Defaults
        ]
    );
    assert_eq!(ConfigLayer::Settings.as_str(), "settings");
    assert_eq!(CLOUD_QUERY_TIMEOUT, std::time::Duration::from_secs(5_u64));
}

#[test]
fn patch_parses_camel_case_top_level_fields() {
    let patch = DynamicTurnConfigPatch::from_value(&json!({
        "enabled": true,
        "initialBudget": 30_u32,
        "additionalBudget": 120_u32
    }));
    assert_eq!(
        patch,
        DynamicTurnConfigPatch {
            enabled: Some(true),
            initial_budget: Some(30_u32),
            additional_budget: Some(120_u32)
        }
    );
}

#[test]
fn patch_parses_snake_case_fields() {
    let patch = DynamicTurnConfigPatch::from_value(&json!({
        "enabled": false,
        "initial_budget": 10_u32,
        "additional_budget": 20_u32
    }));
    assert_eq!(patch.enabled, Some(false));
    assert_eq!(patch.initial_budget, Some(10_u32));
    assert_eq!(patch.additional_budget, Some(20_u32));
}

#[test]
fn patch_parses_wrapped_objects() {
    let camel = DynamicTurnConfigPatch::from_value(&json!({
        "dynamicTurnBudget": { "enabled": true, "initialBudget": 8_u32 }
    }));
    assert_eq!(camel.enabled, Some(true));
    assert_eq!(camel.initial_budget, Some(8_u32));
    assert_eq!(camel.additional_budget, None);

    let dtb = DynamicTurnConfigPatch::from_value(&json!({
        "dtb": { "additional_budget": 44_u32 }
    }));
    assert_eq!(dtb.enabled, None);
    assert_eq!(dtb.additional_budget, Some(44_u32));
}

#[test]
fn patch_ignores_mismatched_types_and_non_objects() {
    let patch = DynamicTurnConfigPatch::from_value(&json!({
        "enabled": "yes",
        "initialBudget": "30",
        "additionalBudget": -1
    }));
    assert_eq!(patch, DynamicTurnConfigPatch::default());
    assert!(patch.is_empty());
    assert_eq!(
        DynamicTurnConfigPatch::from_value(&json!([1_u32, 2_u32])),
        DynamicTurnConfigPatch::default()
    );
}

#[test]
fn apply_to_overrides_only_declared_fields() {
    let defaults = DynamicTurnConfig::default();
    let patch = DynamicTurnConfigPatch {
        enabled: Some(true),
        initial_budget: None,
        additional_budget: Some(7_u32),
    };
    let merged = patch.apply_to(defaults);
    assert!(merged.enabled);
    assert_eq!(merged.initial_budget, 25_u32);
    assert_eq!(merged.additional_budget, 7_u32);
}

#[test]
fn resolve_config_lets_higher_priority_layers_win_per_field() {
    let defaults = DynamicTurnConfig::default();
    // 高 → 低：settings → 本地 → 云端。
    let layers = [
        // settings 只声明 enabled。
        DynamicTurnConfigPatch {
            enabled: Some(true),
            initial_budget: None,
            additional_budget: None,
        },
        // 本地声明 initial。
        DynamicTurnConfigPatch {
            enabled: Some(false),
            initial_budget: Some(40_u32),
            additional_budget: None,
        },
        // 云端声明 additional 与 enabled。
        DynamicTurnConfigPatch {
            enabled: Some(false),
            initial_budget: Some(99_u32),
            additional_budget: Some(200_u32),
        },
    ];
    let config = resolve_config(defaults, &layers);
    assert!(config.enabled);
    assert_eq!(config.initial_budget, 40_u32);
    assert_eq!(config.additional_budget, 200_u32);
}

#[test]
fn resolve_config_without_layers_keeps_defaults() {
    let defaults = DynamicTurnConfig::default();
    assert_eq!(resolve_config(defaults, &[]), defaults);
    assert_eq!(
        resolve_config(defaults, &[DynamicTurnConfigPatch::default()]),
        defaults
    );
}

#[test]
fn cloud_layer_failure_means_the_layer_is_absent() {
    let defaults = DynamicTurnConfig::default();
    // 云端拉取失败时调用方只传其余层，本地层照常生效（设计稿「按默认/低优先级配置继续」）。
    let layers = [DynamicTurnConfigPatch {
        enabled: Some(true),
        initial_budget: Some(12_u32),
        additional_budget: None,
    }];
    let config = resolve_config(defaults, &layers);
    assert!(config.enabled);
    assert_eq!(config.initial_budget, 12_u32);
    assert_eq!(config.additional_budget, 100_u32);
}
