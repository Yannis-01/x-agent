//! 区间压缩配置的单元测试：三态开关、显式开关与杀开关优先级。
//!
//! 环境变量是进程级的，用例须持 `crate::support::env_lock` 串行执行（该锁同时安装测试环境服务）。

use super::*;
use crate::support::env_lock::env_lock;

const ENABLED: &str = "CODEAGENT3_COMPRESS_RANGE";
const DISABLED: &str = "DISABLE_COMPRESS_RANGE";

fn clear_switches() {
    // SAFETY: 调用方持有环境变量锁，串行改动进程级开关。
    unsafe {
        std::env::remove_var(ENABLED);
        std::env::remove_var(DISABLED);
    }
}

/// UT for 未配置：两个开关都不存在时为 `Default`（由用户设置决定，缺省关闭）。
#[test]
fn defaults_to_the_default_mode() {
    let _guard = env_lock();
    clear_switches();
    assert_eq!(
        CompactRangeConfig::from_env().mode,
        CompactRangeMode::Default
    );
}

/// UT for 显式开启：`CODEAGENT3_COMPRESS_RANGE=1` 为 `Enabled`。
#[test]
fn explicit_switch_enables() {
    let _guard = env_lock();
    clear_switches();
    // SAFETY: 持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::set_var(ENABLED, "1") };
    assert_eq!(
        CompactRangeConfig::from_env().mode,
        CompactRangeMode::Enabled
    );
    clear_switches();
}

/// UT for 显式关闭：`CODEAGENT3_COMPRESS_RANGE=0` 为 `Disabled`，不能被用户设置打开。
#[test]
fn explicit_switch_disables() {
    let _guard = env_lock();
    clear_switches();
    // SAFETY: 持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::set_var(ENABLED, "0") };
    assert_eq!(
        CompactRangeConfig::from_env().mode,
        CompactRangeMode::Disabled
    );
    clear_switches();
}

/// UT for 杀开关优先：`DISABLE_COMPRESS_RANGE` 覆盖显式开启。
#[test]
fn the_disable_switch_wins() {
    let _guard = env_lock();
    clear_switches();
    // SAFETY: 持有环境变量锁，串行改动进程级开关。
    unsafe {
        std::env::set_var(ENABLED, "1");
        std::env::set_var(DISABLED, "1");
    }
    assert_eq!(
        CompactRangeConfig::from_env().mode,
        CompactRangeMode::Disabled
    );
    clear_switches();
}

/// UT for 构造函数：`explicit` 只区分显式开/关，不改作用域。
#[test]
fn explicit_constructor_keeps_the_tool_scope() {
    assert_eq!(
        CompactRangeConfig::explicit(true).mode,
        CompactRangeMode::Enabled
    );
    assert_eq!(
        CompactRangeConfig::explicit(false).mode,
        CompactRangeMode::Disabled
    );
    assert!(CompactRangeConfig::disabled().tool_scope.is_none());
}
