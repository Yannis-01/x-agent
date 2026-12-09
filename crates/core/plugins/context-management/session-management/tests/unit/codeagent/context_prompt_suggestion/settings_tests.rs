//! 配置层读取的单元测试：层顺序、覆盖语义与「读不出来」的回退。
//!
//! 这里只测纯函数 [`enabled_from_layers`]：真实的 `SettingsProvider` 由配置插件提供，本插件
//! 的生成入口通过 [`PromptSuggestionSettingsSource`] 端口注入读取器，不需要在单测里装配配置
//! 插件。

use configuration_and_feature_flags_contracts::settings::{
    ConfigLayer, ConfigSource, Document, LayerStatus, SettingsValue,
};

use super::*;

/// 构造一层配置：`values` 为 `None` 表示该层没有取值。
fn layer(
    source: ConfigSource,
    status: LayerStatus,
    values: Option<&[(&str, SettingsValue)]>,
) -> ConfigLayer {
    ConfigLayer {
        source,
        status,
        values: values.map(|values| {
            values
                .iter()
                .map(|(key, value)| ((*key).to_owned(), value.clone()))
                .collect::<Document>()
        }),
        hash: None,
    }
}

/// 只带开关字段的一层。
fn flag(source: ConfigSource, enabled: SettingsValue) -> ConfigLayer {
    layer(
        source,
        LayerStatus::Included,
        Some(&[(PROMPT_SUGGESTION_ENABLED_FIELD, enabled)]),
    )
}

#[test]
fn no_layers_means_the_field_is_unset() {
    assert_eq!(enabled_from_layers(&[]), None);
}

#[test]
fn a_single_layer_supplies_the_value() {
    assert_eq!(
        enabled_from_layers(&[flag(ConfigSource::User, SettingsValue::Bool(false))]),
        Some(false)
    );
    assert_eq!(
        enabled_from_layers(&[flag(ConfigSource::Project, SettingsValue::Bool(true))]),
        Some(true)
    );
}

#[test]
fn later_layers_override_earlier_ones_in_the_documented_order() {
    // User → Additional → Project → Local → Flag，后者覆盖前者。
    let layers = [
        flag(ConfigSource::User, SettingsValue::Bool(false)),
        flag(ConfigSource::Additional, SettingsValue::Bool(false)),
        flag(ConfigSource::Project, SettingsValue::Bool(false)),
        flag(ConfigSource::Local, SettingsValue::Bool(true)),
        flag(ConfigSource::Flag, SettingsValue::Bool(false)),
    ];
    assert_eq!(enabled_from_layers(&layers), Some(false));

    let layers = [
        flag(ConfigSource::User, SettingsValue::Bool(false)),
        flag(ConfigSource::Local, SettingsValue::Bool(true)),
    ];
    assert_eq!(enabled_from_layers(&layers), Some(true));
}

#[test]
fn missing_and_disabled_layers_are_skipped() {
    let layers = [
        layer(ConfigSource::User, LayerStatus::Missing, None),
        layer(ConfigSource::Additional, LayerStatus::Disabled, None),
        flag(ConfigSource::Project, SettingsValue::Bool(false)),
    ];
    assert_eq!(enabled_from_layers(&layers), Some(false));
}

#[test]
fn a_layer_without_the_field_does_not_override() {
    let layers = [
        flag(ConfigSource::User, SettingsValue::Bool(false)),
        layer(
            ConfigSource::Local,
            LayerStatus::Included,
            Some(&[("otherField", SettingsValue::Bool(true))]),
        ),
    ];
    assert_eq!(enabled_from_layers(&layers), Some(false));
}

#[test]
fn an_explicit_null_counts_as_unset() {
    let layers = [
        flag(ConfigSource::User, SettingsValue::Bool(false)),
        flag(ConfigSource::Local, SettingsValue::Null),
    ];
    assert_eq!(enabled_from_layers(&layers), Some(false));
}

#[test]
fn a_non_boolean_value_falls_back_to_the_default() {
    // 类型不符：调用方回退默认（启用），不把功能静默关掉。
    let layers = [flag(
        ConfigSource::User,
        SettingsValue::String("no".to_owned()),
    )];
    assert_eq!(enabled_from_layers(&layers), None);
}

#[test]
fn the_registration_declares_the_owned_field_with_the_enabled_default() {
    let registration = registration();
    assert_eq!(registration.owner, SETTINGS_OWNER);
    let [field] = registration.fields.as_slice() else {
        panic!("本插件只拥有一个配置字段");
    };
    assert_eq!(field.path, PROMPT_SUGGESTION_ENABLED_FIELD);
    assert_eq!(
        field.default,
        Some(SettingsValue::Bool(PROMPT_SUGGESTION_ENABLED_DEFAULT))
    );
}
