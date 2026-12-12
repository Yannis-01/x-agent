//! 目标闭环（goal）的事件契约：`session.goal.updated` 的载荷与事件标记类型。
//!
//! 发布方是 `execution_plans` 插件，接收方是宿主的事件转发表和客户端。
//!
//! # 这三个载荷类型的来源
//!
//! 契约仓的 `core-wire` 已经定稿了同名的三个类型。Core 当前编译的 `core-wire` 版本把它们钉在
//! 更早的修订上，里面还没有这三个类型，所以这里按相同的名称和序列化形状再定义一次。契约更新
//! 之后，这三个类型改成从 `core_wire::events::session` 引入即可，事件标记类型不用动。
//!
//! 这里不生成 OpenAPI 文档，所以没有 `schemars` 的派生和属性。

use core_wire::responses::session::ThreadGoalValue;

/// `session.goal.updated` 事件的 `type` 字段。
#[derive(Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
pub enum EventSessionGoalUpdatedType {
    #[serde(rename = "session.goal.updated")]
    SessionGoalUpdated,
}

/// `session.goal.updated` 事件的内容。
#[derive(Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct EventSessionGoalUpdatedProperties {
    /// 发起会话的标识。
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// 写入之后的完整目标；目标被清除时为 null。
    pub goal: Option<ThreadGoalValue>,
}

/// `session.goal.updated` 事件：会话的目标被写入。
#[derive(Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct EventSessionGoalUpdated {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventSessionGoalUpdatedType,
    pub properties: EventSessionGoalUpdatedProperties,
}

/// `session.goal.updated`：会话的目标被写入。目标被清除时载荷里的目标为空。
pub struct SessionGoalUpdatedEvent;

impl cordis_plugin_sdk::Event for SessionGoalUpdatedEvent {
    const NAME: &'static str = "session.goal.updated";
    type Args = EventSessionGoalUpdated;
    type Output = ();
}
