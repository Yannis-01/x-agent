//! 目录路由匹配：读 `payload.directory`，不反查任何业务域。
//!
//! 两个隔离维度串行嵌套：服务端按 `directory` 硬过滤（同项目跨会话可见），
//! 客户端按 `properties.sessionID` 软分流。`workspace` 是名义维度，
//! 沿用现状保留在查询参数中但不作为实际隔离键。
//!
//! 临时状态：业务插件尚未发出 `directory`，实例级流暂时放行无目录事件
//! （见 [`matches_instance`]）；业务侧接入后恢复硬过滤。

use core_contracts::sse_event::ServerEvent;

/// 全局事件流直通的事件类型。
///
/// 前半段为 v1 出口兼容契约的全集（20 个，不可收缩——SDK 转换层无法凭空补出
/// 服务端未放行的全局事件）；后半段为本系统新增的会话生命周期类型（只增不减）。
/// 尚未实现的类型（team.*/plugin.*/mcp.* 等）不会出现，出现即直通。
pub const GLOBAL_EVENT_TYPES: [&str; 29] = [
    // v1 出口兼容契约全集（原样保留）
    "team.member.status.changed",
    "team.member.mode.changed",
    "team.member.terminated",
    "team.deleted",
    "installation.updated",
    "plugin.list.changed",
    "plugin.added",
    "plugin.removed",
    "mcp.tools.changed",
    "global.config.updated",
    "server.instance.disposed",
    "server.reloaded",
    "tui.prompt.inject_request",
    "tui.prompt.append_request",
    "session.aborted_silent",
    "lsp.updated",
    "component.status.updated",
    "permission.asked",
    "question.asked",
    "permission.timeout",
    // 本系统新增（只增不减）
    "session.created",
    "session.updated",
    "session.archived",
    "session.restored",
    "session.deleted",
    "session.next.deleted",
    "permission.replied",
    "permission.mode_changed",
    // 工作区级的规则更新没有会话，只能从全局事件流收到。
    "permission.rules_updated",
];

/// 实例级流的路由参数。
#[derive(Clone, Debug, Default)]
pub struct EventRouting {
    /// 事件目录过滤键；`None` 接收所有事件。临时：无目录事件也放行实例级流。
    pub directory: Option<String>,
    /// 名义维度：沿用查询参数兼容，不作为实际隔离键。
    pub workspace: Option<String>,
    /// 绑定的会话 ID。定向通道已停用（分片流随广播分发、按 sessionID 软分流），
    /// 参数保留兼容既有订阅方。
    pub session_id: Option<String>,
}

/// 判断事件是否应推给实例级流。
///
/// `server.instance.disposed` 是实例级生命周期信号，无目录也无会话，
/// 不受目录过滤约束，仍须到达已建立的实例流连接。
///
/// 临时放行：业务插件尚未在事件载荷上发出 `directory`，无目录事件暂时进入
/// 全部实例级流，避免实例 SSE 断流；带目录的事件仍按目录硬过滤。
/// 业务侧接入 directory 后恢复"缺目录只走全局流"的硬过滤。
pub(crate) fn matches_instance(event: &ServerEvent, routing: &EventRouting) -> bool {
    if event.session_id.is_none() && event.event_type == "server.instance.disposed" {
        return true;
    }
    match (&routing.directory, event.directory()) {
        // A workspace catalog refresh is only relevant to that directory's streams.
        (None, Some(_)) if event.event_type == "providers.refreshed" => false,
        // 临时：无目录事件放行所有实例流（含 `message.part.*` 等流式增量的广播路径）。
        (_, None) => true,
        (None, _) => true,
        (Some(expected), Some(actual)) => directories_equal(expected, actual),
    }
}

/// 判断事件是否应推给全局级流。
pub(crate) fn matches_global(event: &ServerEvent) -> bool {
    event.directory().is_none() || GLOBAL_EVENT_TYPES.contains(&event.event_type.as_str())
}

/// 目录等价比较：分隔符归一化 + 去尾部分隔符后按字面比较。
pub(crate) fn directories_equal(left: &str, right: &str) -> bool {
    let (left, right) = (normalize_directory(left), normalize_directory(right));
    // 事件侧 directory 来自服务端存储的 root_path，客户端无法修正其大小写——
    // Windows 路径大小写不敏感，必须在比较侧吸收（v1 出口兼容契约 §7）。
    if cfg!(windows) {
        left.eq_ignore_ascii_case(&right)
    } else {
        left == right
    }
}

fn normalize_directory(value: &str) -> String {
    let trimmed = value.trim().replace('\\', "/");
    if trimmed == "/" {
        trimmed
    } else {
        trimmed.trim_end_matches('/').to_owned()
    }
}
#[cfg(test)]
#[path = "../../../tests/unit/plugin/sse_event_bus/routing.rs"]
mod routing_tests;
