//! 成员运行模式的解析：把用户输入的 `teammateMode` 翻成本期接受的运行位置。
//!
//! 取值集合就是契约的 [`RuntimeLocation`]（`auto` / `in_process` / `tmux` / `iterm2`），不新造
//! 第二套枚举：配置、请求与档案讲同一门语言，少一处"两个枚举取值对不齐"的漂移。
//!
//! # 非法值不静默回退
//!
//! 解析失败返回 [`AgentCoordinationError::InvalidMode`]，`mode` 原样保留用户输入。回退 `auto`
//! 会让"我明明配了 tmux，成员却跑在进程内"变成静默事实——这正是 F-TC-03 明确禁止的那类
//! 静默降级。
//!
//! # 写法约定
//!
//! 契约序列化名是 `snake_case`（`in_process`），命令行与 settings 里更常见的是
//! `in-process`。两者都接受，并忽略大小写：`iterm2` / `iTerm2` 是同一个取值。其余拼写不做
//! 模糊匹配——`inproc`、`tmux2` 一律按非法值拒绝，免得"看起来像"的输入被猜成另一个后端。

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::team::RuntimeLocation;

/// 没有显式配置时的成员运行模式。
///
/// 与设计默认值一致：`auto` 允许探测，探测不到分屏能力时记本会话降级并通知一次，而不是让
/// 派生直接失败。
pub const DEFAULT_TEAMMATE_MODE: RuntimeLocation = RuntimeLocation::Auto;

/// 把一个用户输入的成员运行模式解析成契约取值。
///
/// 接受 `auto`、`in-process` / `in_process`、`tmux`、`iterm2`（大小写不敏感，允许首尾空白）。
///
/// # 错误
///
/// 其他输入返回 [`AgentCoordinationError::InvalidMode`]，`mode` 是去掉首尾空白后的原始输入。
pub fn parse_teammate_mode(raw: &str) -> Result<RuntimeLocation, AgentCoordinationError> {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "auto" => Ok(RuntimeLocation::Auto),
        "in-process" | "in_process" => Ok(RuntimeLocation::InProcess),
        "tmux" => Ok(RuntimeLocation::Tmux),
        "iterm2" => Ok(RuntimeLocation::Iterm2),
        _ => Err(AgentCoordinationError::InvalidMode {
            mode: raw.trim().to_owned(),
        }),
    }
}

/// 返回一个运行位置在配置与档案里的稳定写法（契约的 `snake_case` 序列化名）。
///
/// 错误文案与日志属性都用它：同一个后端在提示、日志与档案里只有一个名字。
pub fn teammate_mode_name(location: RuntimeLocation) -> &'static str {
    match location {
        RuntimeLocation::Auto => "auto",
        RuntimeLocation::InProcess => "in_process",
        RuntimeLocation::Tmux => "tmux",
        RuntimeLocation::Iterm2 => "iterm2",
    }
}

#[cfg(test)]
#[path = "../../tests/unit/team/mode/tests.rs"]
mod tests;
