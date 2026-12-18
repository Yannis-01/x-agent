//! 目标闭环（goal）的事件契约：`session.goal.updated` 的载荷与事件标记类型。
//!
//! 发布方是 `execution_plans` 插件，接收方是宿主的事件转发表和客户端。
//!
//! # 事件形态：统一信封
//!
//! 进程内事件的 [`Args`](cordis_plugin_sdk::Event::Args) 是统一信封
//! [`EventEnvelope`]，业务数据放在 `properties` 里（类型是
//! [`EventSessionGoalUpdatedProperties`]）。信封由发布方在发布时用
//! [`SessionGoalUpdatedEvent::envelope`] 组装：可见性固定为对外（`Public`）、来源固定为
//! [`EVENT_SOURCE`]、会话路由由外层 `session_id` 携带；编号与时间由发布方生成后传入。
//!
//! # 三个 wire 类型的来源
//!
//! 契约仓的 `core-wire` 已经定稿了同名的三个类型。Core 当前编译的 `core-wire` 版本把它们钉在
//! 更早的修订上，里面还没有这三个类型，所以这里按相同的名称和序列化形状再定义一次。契约更新
//! 之后，这三个类型改成从 `core_wire::events::session` 引入即可，事件标记类型不用动。
//!
//! [`EventSessionGoalUpdated`] 与 [`EventSessionGoalUpdatedType`] 是**对外传输形状**
//! （客户端解码 wire 帧用），不再作为进程内事件的载荷；进程内只发布统一信封。
//!
//! 这里不生成 OpenAPI 文档，所以没有 `schemars` 的派生和属性。

pub use core_domain_events::{EventEnvelope, EventVisibility};
use cordis_plugin_sdk::Event as _;
use core_wire::responses::session::ThreadGoalValue;

/// `session.goal.updated` 事件外层的 `source` 字段：发布它的插件。
pub const EVENT_SOURCE: &str = "execution-plans";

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

/// `session.goal.updated` 事件在 wire 上的帧形状：`{id, type, properties}`。
///
/// 这是客户端按契约解码的对外传输类型；进程内事件用统一信封（见模块文档），SSE 发送前
/// 才翻译成这个形状。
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
    type Args = EventEnvelope<EventSessionGoalUpdatedProperties>;
    type Output = ();
}

impl SessionGoalUpdatedEvent {
    /// 组装 `session.goal.updated` 的统一信封。
    ///
    /// 可见性与来源由事件定义决定，固定为对外事件与 [`EVENT_SOURCE`]，发布方不能改；
    /// `event_id` 与 `timestamp` 由发布方生成（编号按时间有序的 36 位 UUID 串，时间是
    /// RFC 3339 的 UTC 毫秒），会话路由由外层 `session_id` 携带。
    pub fn envelope(
        event_id: String,
        timestamp: String,
        session_id: &str,
        properties: EventSessionGoalUpdatedProperties,
    ) -> EventEnvelope<EventSessionGoalUpdatedProperties> {
        EventEnvelope::new(event_id, Self::NAME, timestamp, properties)
            .with_visibility(EventVisibility::Public)
            .with_source(EVENT_SOURCE)
            .with_session_id(session_id)
    }
}

#[cfg(test)]
#[path = "../tests/unit/events.rs"]
mod tests;
