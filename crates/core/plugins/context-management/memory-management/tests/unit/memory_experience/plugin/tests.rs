//! Configuration precedence tests for the memory-experience plugin.

use configuration_and_feature_flags_contracts::settings::{Document, SettingsValue};

use super::resolve_experience_config;
use crate::memory_experience::MemoryExperienceConfig;

fn settings_document(entries: &[(&str, serde_json::Value)]) -> Document {
    entries
        .iter()
        .map(|(key, value)| {
            let value: SettingsValue = serde_json::from_value(value.clone()).unwrap();
            ((*key).to_owned(), value)
        })
        .collect()
}

#[test]
fn env_disable_overrides_auto_memory_enabled_true_in_settings() {
    let base = MemoryExperienceConfig::default();
    let settings = settings_document(&[
        ("autoMemoryEnabled", serde_json::json!(true)),
        ("experienceEnabled", serde_json::json!(true)),
    ]);
    let (resolved, directory) = resolve_experience_config(&base, Some(&settings), true);
    assert!(!resolved.auto_memory_enabled);
    assert!(resolved.experience_enabled);
    assert!(directory.is_none());

    let (resolved, _) = resolve_experience_config(&base, Some(&settings), false);
    assert!(resolved.auto_memory_enabled);
    assert!(resolved.experience_enabled);
}

#[test]
fn settings_values_override_base_when_env_is_not_disabled() {
    let base = MemoryExperienceConfig::default();
    let settings = settings_document(&[
        ("autoMemoryEnabled", serde_json::json!(false)),
        ("experienceEnabled", serde_json::json!(false)),
        ("autoMemoryDirectory", serde_json::json!("  /tmp/memory  ")),
    ]);
    let (resolved, directory) = resolve_experience_config(&base, Some(&settings), false);
    assert!(!resolved.auto_memory_enabled);
    assert!(!resolved.experience_enabled);
    assert_eq!(directory.as_deref(), Some("/tmp/memory"));
}
