//! `file_history_enabled` 判定链的单元测试。
//!
//! 判定链末端接 Settings 的 `fileCheckpointingEnabled`；环境变量与 ACP 模式始终压过配置键。

use super::*;

/// 判定链的顺序：环境变量禁用 > SDK 强制启用 > ACP bypass > Settings 键 > 缺省开启。
///
/// 每个用例只设置自己需要的环境变量，其余清空；Settings 键通过
/// [`file_history_enabled_with`] 的参数传入，不读进程环境。
#[test]
fn checkpointing_priority_table() {
    let _environment = crate::support::env_lock::env_lock();
    let _guard = SwitchEnvGuard;
    struct Case {
        name: &'static str,
        disable: Option<&'static str>,
        enable: Option<&'static str>,
        acp_mode: Option<&'static str>,
        configured: Option<bool>,
        expected: bool,
    }
    let cases = [
        Case {
            name: "缺省开启",
            disable: None,
            enable: None,
            acp_mode: None,
            configured: None,
            expected: true,
        },
        Case {
            name: "配置显式 false 关闭",
            disable: None,
            enable: None,
            acp_mode: None,
            configured: Some(false),
            expected: false,
        },
        Case {
            name: "配置显式 true 保持不变",
            disable: None,
            enable: None,
            acp_mode: None,
            configured: Some(true),
            expected: true,
        },
        Case {
            name: "环境变量禁用压过配置 true",
            disable: Some("true"),
            enable: None,
            acp_mode: None,
            configured: Some(true),
            expected: false,
        },
        Case {
            name: "环境变量禁用压过 SDK 强制启用（禁用最高优先级）",
            disable: Some("1"),
            enable: Some("true"),
            acp_mode: None,
            configured: Some(true),
            expected: false,
        },
        Case {
            name: "SDK 强制启用压过配置 false",
            disable: None,
            enable: Some("yes"),
            acp_mode: None,
            configured: Some(false),
            expected: true,
        },
        Case {
            name: "ACP bypass 压过配置 false",
            disable: None,
            enable: None,
            acp_mode: Some("bypassPermissions"),
            configured: Some(false),
            expected: true,
        },
        Case {
            name: "禁用环境变量仍压过 ACP bypass",
            disable: Some("on"),
            enable: None,
            acp_mode: Some("bypassPermissions"),
            configured: Some(true),
            expected: false,
        },
        Case {
            name: "非真值环境变量不改变判定",
            disable: Some("0"),
            enable: None,
            acp_mode: Some("default"),
            configured: Some(false),
            expected: false,
        },
        Case {
            name: "ACP 其它模式不启用",
            disable: None,
            enable: None,
            acp_mode: Some("plan"),
            configured: None,
            expected: true,
        },
    ];
    for case in cases {
        set_env(DISABLE_ENV, case.disable);
        set_env(ENABLE_ENV, case.enable);
        set_env(ACP_PERMISSION_MODE_ENV, case.acp_mode);
        assert_eq!(
            file_history_enabled_with(case.configured),
            case.expected,
            "{}",
            case.name
        );
    }
}

/// 不带参数的入口等价于「Settings 未配置」。
#[test]
fn enabled_without_settings_matches_default_entry() {
    let _environment = crate::support::env_lock::env_lock();
    let _guard = SwitchEnvGuard;
    set_env(DISABLE_ENV, None);
    set_env(ENABLE_ENV, None);
    set_env(ACP_PERMISSION_MODE_ENV, None);
    assert_eq!(file_history_enabled(), file_history_enabled_with(None));
    assert!(file_history_enabled());
}

/// 开关环境变量的用例守卫：用例结束清空本用例设置的全部变量。
struct SwitchEnvGuard;

impl Drop for SwitchEnvGuard {
    fn drop(&mut self) {
        for name in [DISABLE_ENV, ENABLE_ENV, ACP_PERMISSION_MODE_ENV] {
            // SAFETY: 用例持有 env_lock，守卫在用例结束时清空本用例设置的变量。
            unsafe { std::env::remove_var(name) };
        }
    }
}

/// 设置或清除一个环境变量。
fn set_env(name: &str, value: Option<&str>) {
    // SAFETY: 调用方持有 env_lock，环境变量只在本用例生命周期内被改写。
    unsafe {
        match value {
            Some(value) => std::env::set_var(name, value),
            None => std::env::remove_var(name),
        }
    }
}
