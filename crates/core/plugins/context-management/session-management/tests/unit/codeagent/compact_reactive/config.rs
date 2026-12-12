//! `reactive_only_mode` 的单元测试：仅响应式模式开关的环境变量判定。

use super::*;

/// 清空本用例涉及的变量；环境变量是进程级的，用例须持 `support::env_lock` 串行执行。
fn clear_env() {
    // SAFETY: 调用方持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") }
}

/// UT for 仅响应式开关：变量未设置时开关为关。
///
/// # Brief
/// 移除 `CODEAGENT_FORCE_REACTIVE_ONLY` 后读取开关，断言为 `false`。
#[test]
fn reactive_only_mode_defaults_to_off() {
    let _env = crate::support::env_lock::env_lock();
    clear_env();

    assert!(!reactive_only_mode());
}

/// UT for 仅响应式开关：变量为真值时开关为开。
///
/// # Brief
/// 把 `CODEAGENT_FORCE_REACTIVE_ONLY` 设为 `1` 后读取开关，断言为 `true`。
#[test]
fn reactive_only_mode_enabled_by_truthy_value() {
    let _env = crate::support::env_lock::env_lock();
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::set_var("CODEAGENT_FORCE_REACTIVE_ONLY", "1") };

    assert!(reactive_only_mode());
}

/// UT for 仅响应式开关：变量为 `false` 时开关为关。
///
/// # Brief
/// 把 `CODEAGENT_FORCE_REACTIVE_ONLY` 设为 `false` 后读取开关，断言为 `false`。
#[test]
fn reactive_only_mode_ignores_false_value() {
    let _env = crate::support::env_lock::env_lock();
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::set_var("CODEAGENT_FORCE_REACTIVE_ONLY", "false") };

    assert!(!reactive_only_mode());
}
