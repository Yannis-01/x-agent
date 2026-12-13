//! 仅响应式模式开关：控制手动压缩是否由响应式压缩路径接管。

/// 仅响应式模式开关的环境变量名。
const REACTIVE_ONLY_ENV: &str = "CODEAGENT_FORCE_REACTIVE_ONLY";

/// 仅响应式模式是否开启：每次调用重读环境变量，未设置时为关闭。
///
/// 真值判定与自动压缩插件读取环境覆写的规则一致：变量存在、值非空、不等于 `"0"` 且不等于
/// `"false"`。该开关只影响手动压缩路径，自动压缩不受它影响。
pub(crate) fn reactive_only_mode() -> bool {
    crate::env_access::ENVIRONMENT
        .var(REACTIVE_ONLY_ENV)
        .is_ok_and(|value| !value.is_empty() && value != "0" && value != "false")
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/compact_reactive/config.rs"]
mod tests;
