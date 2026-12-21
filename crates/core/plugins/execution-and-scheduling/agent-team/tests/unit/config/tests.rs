//! `teammateDefaultModel` 的三态解析：未配置、`inherit`、`provider/model[@effort]`。
//!
//! 非法值必须回 [`TeammateDefaultModelParse::Invalid`]，由调用方按未配置处理并记 WARN；
//! 解析本身不猜近似值。

use agent_team_contracts::team::MemberModel;

use super::{
    TeammateDefaultModelParse,
    TeammateDefaultModelParse::{Invalid, Parsed, Unset},
    parse_teammate_default_model,
};

/// 缺少配置与空白值都表示"不指定"。
#[test]
fn an_absent_or_blank_setting_is_unset() {
    for raw in [None, Some(""), Some("   "), Some("\t\n")] {
        assert_eq!(
            parse_teammate_default_model(raw),
            Unset,
            "raw value {raw:?} must be unset"
        );
    }
}

/// `inherit` 大小写不敏感，表示跟随 leader。
#[test]
fn inherit_maps_to_the_inherit_variant() {
    for raw in ["inherit", "Inherit", "INHERIT", " inherit "] {
        assert_eq!(
            parse_teammate_default_model(Some(raw)),
            Parsed(MemberModel::Inherit),
            "raw value {raw:?} must inherit"
        );
    }
}

/// `provider/model` 解析为不带推理强度的指定模型。
#[test]
fn provider_and_model_parse_without_reasoning_effort() {
    assert_eq!(
        parse_teammate_default_model(Some("openai/gpt-5")),
        Parsed(MemberModel::Specific {
            provider: "openai".to_owned(),
            model: "gpt-5".to_owned(),
            reasoning_effort: None,
        })
    );
}

/// `provider/model@effort` 带上推理强度。
#[test]
fn an_at_suffix_parses_the_reasoning_effort() {
    assert_eq!(
        parse_teammate_default_model(Some("deepseek/deepseek-v4@high")),
        Parsed(MemberModel::Specific {
            provider: "deepseek".to_owned(),
            model: "deepseek-v4".to_owned(),
            reasoning_effort: Some("high".to_owned()),
        })
    );
}

/// 缺提供方、缺模型、空推理强度与多余分隔符都是非法值。
#[test]
fn malformed_values_are_invalid_instead_of_guessed() {
    for raw in [
        "inherit@high",
        "/model",
        "provider/",
        "provider",
        "provider/model@",
        "provider/model@high@low",
        "provider/model/extra",
        "provider//model",
    ] {
        assert_eq!(
            parse_teammate_default_model(Some(raw)),
            Invalid,
            "raw value {raw:?} must be rejected"
        );
    }
}
