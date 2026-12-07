use crate::settings::{SkillSettings, settings_from_effective};
use skill_command_contracts::SkillState;

#[test]
fn settings_are_read_from_the_effective_document() {
    let effective = serde_json::json!({
        "skillOverrides": { "alpha": "name-only", "beta": "user-only", "gamma": "off", "bad": "sideways", "number": 2 },
        "skills": { "paths": [" /extra/skills ", "", "/more/skills"] },
        "skillBudgetPercent": 0.02,
        "skillSearchEnabled": true,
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
    assert_eq!(settings.budget_percent, 0.02);
    assert!(settings.search_enabled);
}

#[test]
fn missing_or_invalid_values_fall_back_to_the_defaults() {
    let defaults = settings_from_effective(&serde_json::json!({}));
    assert_eq!(defaults, SkillSettings::default());
    assert_eq!(defaults.budget_percent, 0.01);

    let invalid = settings_from_effective(&serde_json::json!({
        "skillOverrides": ["not", "an", "object"],
        "skills": "not-an-object",
        "skillBudgetPercent": 2.5,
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
            "skillBudgetPercent",
            "skillSearchEnabled"
        ]
    );
}
