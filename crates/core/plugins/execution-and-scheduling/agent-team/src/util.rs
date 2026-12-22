//! 团队层的小工具函数。
//!
//! 拆分备注（2026-12-16）：这三个纯函数随原 `agent_coordination` 的 `subagent` 侧拆分复制
//! 而来——团队生命周期层在唤醒 leader 与装配成员会话时使用它们。两侧各持一份（避免为纯
//! 函数引入共享 crate），行为由两侧单测钉住同一断言。

use context_management_contracts::context::PermissionMode;

/// 唤醒 prompt 里成员汇报摘要的上限（字符）。
///
/// 与 `subagent` 侧同名常量同值：唤醒链路只把摘要截到这个长度，全文留在邮箱里。
pub const WAKEUP_SUMMARY_MAX_CHARS: usize = 120;

/// 按字符保留尾部，截断时在前面补一个省略号。
///
/// 长度按 `char` 而不是字节算：按字节截会把多字节字符切成无效的 UTF-8。返回值满足
/// `chars().count() <= limit`——省略号计入上限，因此截断后正好是 `limit` 个字符；
/// 未截断时原样返回，连省略号都不加，调用方据此判断“有没有被截过”。`limit` 为 0 时
/// 只能返回空串：连省略号都放不下。
pub fn truncate_tail(text: &str, limit: usize) -> String {
    let length = text.chars().count();
    if length <= limit {
        return text.to_owned();
    }
    if limit == 0 {
        return String::new();
    }
    let tail: String = text.chars().skip(length - (limit - 1)).collect();
    format!("…{tail}")
}

/// 把 `snake_case` 权限模式名映射成会话契约的 [`PermissionMode`]。
///
/// 不认识的名称不猜：返回 `None` 并记一次 WARN，回退会话默认模式，具体取哪个由会话/宿主决定。
pub(crate) fn permission_mode(name: Option<&str>) -> Option<PermissionMode> {
    let name = name?;
    let mode = match name {
        "default" => PermissionMode::Default,
        "plan" => PermissionMode::Plan,
        "acceptEdits" | "accept_edits" => PermissionMode::AcceptEdits,
        "dontAsk" | "dont_ask" => PermissionMode::DontAsk,
        "bypassPermissions" | "bypass_permissions" => PermissionMode::BypassPermissions,
        "auto" => PermissionMode::Auto,
        _ => {
            agent_telemetry::event!(
                Warn,
                "the session permission mode is unknown; falling back to the session default mode",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                { "error.type" = "unknown_permission_mode" },
                "the session permission mode is unknown; falling back to the session default mode"
            );
            return None;
        }
    };
    Some(mode)
}

#[cfg(test)]
#[path = "../tests/unit/util/tests.rs"]
mod tests;
