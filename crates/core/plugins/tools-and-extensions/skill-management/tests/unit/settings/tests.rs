use crate::settings::{SkillSettings, settings_from_effective};
use skill_command_contracts::SkillState;

#[test]
fn settings_are_read_from_the_effective_document() {
    let effective = serde_json::json!({
        "skillOverrides": { "alpha": "name-only", "beta": "user-only", "gamma": "off", "bad": "sideways", "number": 2_i32 },
        "skills": { "paths": [" /extra/skills ", "", "/more/skills"] },
        "skillSearchEnabled": false,
        "alwaysResidentSkills": [" deploy ", "", "review"],
        "unrelated": "value",
    });
    let settings = settings_from_effective(&effective);
    assert_eq!(
        settings.overrides,
        [
            ("alpha".to_owned(), SkillState::NameOnly),
            ("beta".to_owned(), SkillState::UserOnly),
            ("gamma".to_owned(), SkillState::Off),
        ]
        .into_iter()
        .collect()
    );
    assert_eq!(settings.skill_paths, ["/extra/skills", "/more/skills"]);
    assert!(!settings.search_enabled);
    assert_eq!(settings.always_resident, ["deploy", "review"]);
}

#[test]
fn missing_or_invalid_values_fall_back_to_the_defaults() {
    let defaults = settings_from_effective(&serde_json::json!({}));
    assert_eq!(defaults, SkillSettings::default());
    // Skill search is on unless the configuration turns it off.
    assert!(defaults.search_enabled);

    let invalid = settings_from_effective(&serde_json::json!({
        "skillOverrides": ["not", "an", "object"],
        "skills": "not-an-object",
        "alwaysResidentSkills": "not-a-list",
        "skillSearchEnabled": "yes",
    }));
    assert_eq!(invalid, SkillSettings::default());
}

#[test]
fn the_registered_fields_are_the_settings_and_the_usage_records() {
    use configuration_and_feature_flags_contracts::settings::{StorageFamily, WritableSource};
    let registration = crate::settings::skill_field_registration();
    let registered = registration
        .fields
        .iter()
        .map(|field| (field.path.as_str(), field.storage_family))
        .collect::<Vec<_>>();
    assert_eq!(
        registered,
        [
            ("skillOverrides", StorageFamily::Settings),
            ("skills", StorageFamily::Settings),
            ("skillSearchEnabled", StorageFamily::Settings),
            ("allowInlineShellInSkills", StorageFamily::Settings),
            ("alwaysResidentSkills", StorageFamily::Settings),
            // 使用记录保存在全局状态文件里。
            ("skillUsage", StorageFamily::CacJson),
        ]
    );
    // 使用记录只认用户级的那一份，项目目录里的文件不能改动它。
    assert_eq!(
        registration.fields[5].writable,
        Some(vec![WritableSource::User])
    );
}

#[test]
fn inline_commands_stay_off_until_the_setting_turns_them_on() {
    assert!(
        !settings_from_effective(&serde_json::json!({})).inline_shell,
        "inline commands are off by default"
    );
    let on = settings_from_effective(&serde_json::json!({
        "allowInlineShellInSkills": true
    }));
    assert!(on.inline_shell);
    // A value that is not a boolean keeps the default.
    let invalid = settings_from_effective(&serde_json::json!({
        "allowInlineShellInSkills": "yes"
    }));
    assert!(!invalid.inline_shell);
}

/// UT for the compatibility field declaration.
///
/// # Brief
/// - Build the declaration contributed by the skill plugin.
/// - Verify the shared owner, user-only scope, and absence of injected defaults.
#[test]
fn ut_compatibility_fields_are_user_only_without_defaults() {
    use configuration_and_feature_flags_contracts::settings::WritableSource;

    let registration = crate::settings::compatibility_field_registration();
    assert_eq!(registration.owner, "compatibility_assets");
    let fields = registration
        .fields
        .iter()
        .map(|field| {
            (
                field.path.as_str(),
                field.writable.as_deref(),
                field.default.as_ref(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        fields,
        [
            ("opencodeCompat", Some(&[WritableSource::User][..]), None),
            ("claudeCompat", Some(&[WritableSource::User][..]), None),
            ("agentsCompat", Some(&[WritableSource::User][..]), None),
        ]
    );
}
