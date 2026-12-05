//! 目录路由匹配：读 `payload.directory`，不反查任何业务域。
//!
//! 两个隔离维度串行嵌套：服务端按 `directory` 硬过滤（同项目跨会话可见），
//! 客户端按 `properties.sessionID` 软分流。`workspace` 是名义维度，
//! 沿用现状保留在查询参数中但不作为实际隔离键。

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
    /// 由接入层验证的所有者；业务事件必须显式携带相同 ownerID。
    pub owner_id: Option<String>,
    /// 事件目录过滤键；`None` 表示不过滤（接收全部事件）。
    pub directory: Option<String>,
    /// 名义维度：沿用查询参数兼容，不作为实际隔离键。
    pub workspace: Option<String>,
    /// 绑定的会话 ID。设置后 SSE 流额外接入该会话的流式增量定向通道。
    pub session_id: Option<String>,
}

/// 判断事件是否应推给实例级流。
///
/// 定向订阅拒绝缺少目录的业务事件。
pub(crate) fn matches_instance(event: &ServerEvent, routing: &EventRouting) -> bool {
    if let Some(owner) = routing.owner_id.as_deref() {
        if event
            .payload
            .get("ownerID")
            .and_then(serde_json::Value::as_str)
            != Some(owner)
        {
            return false;
        }
    }
    match (&routing.directory, event.directory()) {
        (None, _) => true,
        (Some(_), None) => {
            event.session_id.is_none() && event.event_type == "server.instance.disposed"
        }
        (Some(expected), Some(actual)) => directories_equal(expected, actual),
    }
}

/// 判断事件是否应推给全局级流。
pub(crate) fn matches_global(event: &ServerEvent) -> bool {
    GLOBAL_EVENT_TYPES.contains(&event.event_type.as_str())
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
