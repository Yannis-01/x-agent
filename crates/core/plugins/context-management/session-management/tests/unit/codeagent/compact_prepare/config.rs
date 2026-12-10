//! `PrepareConfig::from_env` 的单元测试：预备功能的默认值与环境变量覆写。

use super::*;

const VARS: &[&str] = &[
    "CODEAGENT3_PREPARED_COMPACTION",
    "DISABLE_PREPARED_COMPACTION",
    "CODEAGENT3_PREPARED_COMPACTION_RATIO",
    "CODEAGENT3_PREPARED_COMPACTION_TTL_MS",
    "CODEAGENT3_PREPARED_COMPACTION_COOLDOWN_MS",
    "CODEAGENT3_PREPARED_COMPACTION_TIMEOUT_MS",
    "CODEAGENT3_PREPARED_COMPACTION_MAX_SCOPES",
    "CODEAGENT3_PREPARED_COMPACTION_MAX_CONCURRENT",
    "CODEAGENT3_PREPARED_COMPACTION_MIN_PREFIX_TOKENS",
];

/// 清空本模块涉及的全部变量；环境变量是进程级的，用例须持 `support::env_lock` 串行执行。
fn clear_env() {
    for name in VARS {
        // SAFETY: 调用方持有环境变量锁，串行改动进程级开关。
        unsafe { std::env::remove_var(name) }
    }
}

/// UT for 预备配置：未设置任何变量时总开关为关闭，其余取默认值。
///
/// # Brief
/// 清空全部变量后读取配置，断言总开关为关闭、比例为 0.75、存活与冷却时长取默认值。
#[test]
fn prepared_compaction_defaults_to_off() {
    let _env = crate::support::env_lock::env_lock();
    clear_env();

    let config = PrepareConfig::from_env();

    assert!(!config.enabled);
    assert_eq!(config.ratio, 0.75);
    assert_eq!(config.ttl, Duration::from_millis(7_200_000));
    assert_eq!(config.cooldown, Duration::from_millis(60_000));
}

/// UT for 预备配置：强制关闭开关的优先级高于显式开启。
///
/// # Brief
/// 同时设置开启变量与强制关闭变量，断言总开关为关闭。
#[test]
fn kill_switch_overrides_explicit_opt_in() {
    let _env = crate::support::env_lock::env_lock();
    clear_env();
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
    unsafe {
        std::env::set_var("CODEAGENT3_PREPARED_COMPACTION", "1");
        std::env::set_var("DISABLE_PREPARED_COMPACTION", "1");
    }

    assert!(!PrepareConfig::from_env().enabled);
}

/// UT for 预备配置：比例越界或无法解析时回退默认值 0.75。
///
/// # Brief
/// 把比例变量分别设为 `0.96`、`0`、`abc`，断言三种取值下比例都为 0.75。
#[test]
fn ratio_out_of_range_falls_back_to_default() {
    let _env = crate::support::env_lock::env_lock();
    clear_env();
    for value in ["0.96", "0", "abc"] {
        // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
        unsafe { std::env::set_var("CODEAGENT3_PREPARED_COMPACTION_RATIO", value) };

        assert_eq!(
            PrepareConfig::from_env().ratio,
            0.75,
            "ratio input {value:?}"
        );
    }
}
