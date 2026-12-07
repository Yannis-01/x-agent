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
fn every_registered_field_is_one_the_settings_read() {
    let registration = crate::settings::skill_field_registration();
    let registered = registration
        .fields
        .iter()
        .map(|field| field.path.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        registered,
        [
            "skillOverrides",
            "skills",
            "skillSearchEnabled",
            "alwaysResidentSkills",
        ]
    );
}
