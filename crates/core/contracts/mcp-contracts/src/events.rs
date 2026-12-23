//! MCP 客户端发布的通知事件。
//!
//! 这里定义四个对外事件，都由 `core-domain-events` 定义的统一外层包装，业务数据只在
//! `properties` 里。对内还是对外由事件定义决定，发布方不能修改。
//!
//! - [`ElicitationRequestedEvent`] 表示服务器向用户发起的问询（elicitation）已经登记、
//!   正在等待用户答复，[`ElicitationCompletedEvent`] 表示问询有了结果。客户端据此显示和
//!   关闭问询的界面，再通过 `mcp.elicitation.reply` 接口提交答复，答复里带上事件给出的
//!   问询标识。
//! - [`ToolsChangedEvent`] 表示一台服务器提供的工具列表发生了变化，客户端据此刷新可用
//!   的工具。
//! - [`ConfigChangedEvent`] 表示持久保存的 MCP 配置有了变化：添加或删除了一台服务器。
//!
//! 把属性转换成对外 SSE 事件的方法也在这里，事件名分别是 `mcp.elicitation_request`、
//! `mcp.elicitation_complete`、`mcp.tools.changed` 和 `mcp.config_changed`：
//! [`ElicitationRequested::public_payload`]、[`ElicitationCompleted::public_payload`]、
//! [`ToolsChanged::public_payload`] 和 [`ConfigChanged::public_payload`]。

use cordis_rs::Event;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::hooks::ElicitationMode;
use crate::status::ElicitationAction;

pub use core_domain_events::{EventEnvelope, EventMeta, EventVisibility};

/// MCP 客户端发布的事件在外层里填写的来源。
pub const EVENT_SOURCE: &str = "mcp";

/// 一个带统一外层的 MCP 通知事件：类型自带可见性，发布方不能修改。
///
/// 标识和时间由发布方生成后交给 [`Self::envelope`]；契约里不生成标识，也不读取进程信息。
pub trait McpEvent: Event<Output = ()> {
    /// 事件的业务属性。
    type Properties;

    /// 这个事件属于哪一层，由事件定义决定。
    const VISIBILITY: EventVisibility;

    /// 用给定的标识和时间生成带统一外层的事件，也就是这个事件发布时使用的参数。
    /// 会话和目录至少提供一个。
    fn envelope(
        event_id: String,
        timestamp: String,
        session_id: Option<&str>,
        workspace: Option<&str>,
        properties: Self::Properties,
    ) -> Self::Args;
}

/// 定义一个 MCP 的对外通知事件：监听器只读取事实，返回值被忽略，属性带统一的外层。
macro_rules! notification {
    ($(#[$meta:meta])* $name:ident => $event:literal, $args:ty) => {
        $(#[$meta])*
        pub struct $name;

        impl Event for $name {
            const NAME: &'static str = $event;
            type Args = EventEnvelope<$args>;
            type Output = ();
        }

        impl McpEvent for $name {
            type Properties = $args;
            const VISIBILITY: EventVisibility = EventVisibility::Public;

            fn envelope(
                event_id: String,
                timestamp: String,
                session_id: Option<&str>,
                workspace: Option<&str>,
                properties: Self::Properties,
            ) -> Self::Args {
                envelope(
                    $event,
                    event_id,
                    timestamp,
                    session_id,
                    workspace,
                    properties,
                )
            }
        }
    };
}

/// 服务器向用户发起的问询，已经登记，正在等待用户答复。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ElicitationRequested {
    /// 发起这次工具调用的会话。连接是整个进程共用的，这里取这台服务器上正在执行的
    /// 工具调用所属的会话；没有这样的调用时为空，外层改填目录。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    /// 发起问询的服务器名。
    pub server_name: String,
    /// 问询标识，答复时用它匹配。网址模式下是服务器给出的标识；表单模式下由
    /// MCP 客户端生成。
    pub elicitation_id: String,
    /// 问询的模式。
    pub mode: ElicitationMode,
    /// 服务器给出的说明。
    pub message: String,
    /// 表单模式下服务器声明的填写格式（JSON Schema）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_schema: Option<Value>,
    /// 网址模式下请用户打开的地址。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// 问询的结果。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElicitationOutcome {
    /// 用户同意，并提供了填写的内容。
    Accept,
    /// 用户不提供内容，操作可以继续。
    Decline,
    /// 用户取消了整个操作，或者服务器在得到答复之前断开了连接。
    Cancel,
    /// 在限定的时间内没有人答复。
    Timeout,
}

impl From<ElicitationAction> for ElicitationOutcome {
    fn from(action: ElicitationAction) -> Self {
        match action {
            ElicitationAction::Accept => Self::Accept,
            ElicitationAction::Decline => Self::Decline,
            ElicitationAction::Cancel => Self::Cancel,
        }
    }
}

/// 一条问询有了结果。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ElicitationCompleted {
    /// 发起这次工具调用的会话，取法与 [`ElicitationRequested::session_id`] 相同。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    /// 发起问询的服务器名。
    pub server_name: String,
    /// 问询标识，与请求事件里的相同。
    pub elicitation_id: String,
    /// 问询的结果。
    pub outcome: ElicitationOutcome,
    /// 用户同意时填写的内容。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
}

notification!(
    /// 服务器向用户发起的问询已经登记，正在等待用户答复。声明式 Hook 直接作出了
    /// 答复的问询不发布这个事件。
    ElicitationRequestedEvent => "mcp/elicitation.requested",
    ElicitationRequested
);

notification!(
    /// 一条问询有了结果：用户答复、没有人答复而超时，或者服务器提前断开了连接。
    ElicitationCompletedEvent => "mcp/elicitation.completed",
    ElicitationCompleted
);

/// 一台服务器提供的工具列表发生了变化。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolsChanged {
    /// 工具列表发生变化的服务器名。
    pub server_name: String,
    /// 变化后这台服务器提供的工具数量；连接断开、工具被移除时为 0。
    pub tool_count: usize,
}

notification!(
    /// 一台服务器提供的工具列表发生了变化：连接成功后工具可用，服务器通知列表有了
    /// 变化，或者连接断开后工具被移除。客户端据此刷新可用的工具。
    ToolsChangedEvent => "mcp/tools.changed",
    ToolsChanged
);

/// 为一条属性组装带统一外层的事件：可见性为对外，来源为 MCP 客户端。
/// 归属会话的事件不写目录；没有会话时写目录。
fn envelope<P>(
    event_type: &str,
    event_id: String,
    timestamp: String,
    session_id: Option<&str>,
    workspace: Option<&str>,
    properties: P,
) -> EventEnvelope<P> {
    let envelope = EventEnvelope::new(event_id, event_type, timestamp, properties)
        .with_visibility(EventVisibility::Public)
        .with_source(EVENT_SOURCE);
    let session_id = session_id.filter(|id| !id.is_empty());
    let workspace = workspace.filter(|id| !id.is_empty());
    let envelope = match session_id {
        Some(session_id) => envelope.with_session_id(session_id),
        None => envelope,
    };
    match (session_id.is_some(), workspace) {
        // 归属会话的事件不写目录，目录由宿主按会话确定。
        (true, _) | (false, None) => envelope,
        (false, Some(workspace)) => envelope.with_workspace(workspace),
    }
}

impl ElicitationRequested {
    /// 转换成对外 SSE 事件 `mcp.elicitation_request` 的属性。
    #[must_use]
    pub fn public_payload(&self) -> Value {
        let mut payload = serde_json::json!({
            "serverName": self.server_name,
            "mode": self.mode,
            "message": self.message,
            "elicitationId": self.elicitation_id,
        });
        if let Some(schema) = &self.requested_schema {
            payload["requestedSchema"] = schema.clone();
        }
        if let Some(url) = &self.url {
            payload["url"] = Value::String(url.clone());
        }
        payload
    }
}

impl ElicitationCompleted {
    /// 转换成对外 SSE 事件 `mcp.elicitation_complete` 的属性。
    #[must_use]
    pub fn public_payload(&self) -> Value {
        serde_json::json!({
            "serverName": self.server_name,
            "elicitationId": self.elicitation_id,
        })
    }
}

impl ToolsChanged {
    /// 转换成对外 SSE 事件 `mcp.tools.changed` 的属性。对外只有 `server` 一个字段，
    /// 与重构前的约定一致；工具数量不对外输出。
    #[must_use]
    pub fn public_payload(&self) -> Value {
        serde_json::json!({
            "server": self.server_name,
        })
    }
}

/// 对持久保存的 MCP 配置所做的修改。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigChangeAction {
    /// 添加了一台服务器。
    Added,
    /// 删除了一台服务器。
    Removed,
}

/// 持久保存的 MCP 配置有了变化：通过 `mcp.add` 添加或通过 `mcp.remove` 删除了一台
/// 服务器。只在会话内存里登记的服务器不改变配置文件，不发布这个事件。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigChanged {
    /// 做了什么：`added` 或 `removed`。
    pub action: ConfigChangeAction,
    /// 服务器的名称。
    pub name: String,
    /// 这台服务器所在的级别，例如 `project`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

notification!(
    /// 持久保存的 MCP 配置有了变化：添加或删除了一台服务器。事件名直接使用对外的
    /// 名称 `mcp.config_changed`，属性与对外的事件一致，读取时不经过翻译。
    ConfigChangedEvent => "mcp.config_changed",
    ConfigChanged
);

impl ConfigChanged {
    /// 转换成对外 SSE 事件 `mcp.config_changed` 的属性：`action`、`name`，以及有值时的
    /// `scope`。
    #[must_use]
    pub fn public_payload(&self) -> Value {
        let mut payload = serde_json::json!({
            "action": self.action,
            "name": self.name,
        });
        if let Some(scope) = &self.scope {
            payload["scope"] = Value::String(scope.clone());
        }
        payload
    }
}

#[cfg(test)]
#[path = "../tests/unit/events/tests.rs"]
mod tests;
