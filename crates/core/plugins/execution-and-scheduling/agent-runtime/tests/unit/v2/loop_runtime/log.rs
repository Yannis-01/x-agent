use super::*;

/// 构造“环境变量未设置”时的读取结果。
fn unset() -> Result<&'static str, &'static std::env::VarError> {
    Err(&std::env::VarError::NotPresent)
}

/// 构造“环境变量取指定值”时的读取结果。
fn set(value: &'static str) -> Result<&'static str, &'static std::env::VarError> {
    Ok(value)
}

#[test]
fn chunk_logging_is_on_unless_the_switch_is_zero() {
    for (value, enabled) in [
        (unset(), true),
        (set("0"), false),
        (set(""), true),
        (set("1"), true),
        (set("00"), true),
        (set("0 "), true),
    ] {
        assert_eq!(
            model_chunk_logging_enabled_for(value),
            enabled,
            "switch = {value:?}"
        );
    }
}
