//! 语言服务宿主向进程内发布的事件。

use cordis_rs::Event;
use core_domain_events::{EventEnvelope, EventVisibility};

/// 写入每条 `lsp.updated` 外层的来源：发布事件的语言服务宿主。
pub const EVENT_SOURCE: &str = "language-service";

/// 某个工作目录的语言服务状态发生了变化。对外投影成 `lsp.updated`。
#[derive(Clone, Debug, PartialEq)]
pub struct LspUpdatedEvent {
    pub properties: LspUpdatedProperties,
}

/// 状态取值。序列化名与读侧翻译的对外词表一致（`initialized` 等），
/// 注册器形态的信封映射要求载荷可序列化。
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum LspStatus {
    Initialized,
    Reinitializing,
    Shutdown,
    Failed,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LspUpdatedProperties {
    /// 这次变化所属的工作目录。
    pub workspace: String,
    pub status: LspStatus,
    /// 仅 `Failed` 时给出，说明原因；不包含本机路径。
    pub error: Option<String>,
}

impl Event for LspUpdatedEvent {
    const NAME: &'static str = "lsp.updated";
    type Args = EventEnvelope<LspUpdatedProperties>;
    type Output = ();
}

impl LspUpdatedEvent {
    /// 构造一条属于 `workspace` 的 `lsp.updated` 外层。
    ///
    /// 可见性与来源由事件类型固定，发布方不能改写；标识与时间由发布方生成后传入，
    /// 契约不生成标识，也不读取进程状态。
    pub fn envelope(
        event_id: String,
        timestamp: String,
        workspace: &str,
        properties: LspUpdatedProperties,
    ) -> EventEnvelope<LspUpdatedProperties> {
        EventEnvelope::new(event_id, <Self as Event>::NAME, timestamp, properties)
            .with_visibility(EventVisibility::Public)
            .with_source(EVENT_SOURCE)
            .with_workspace(workspace)
    }
}

#[cfg(test)]
#[path = "../tests/unit/events.rs"]
mod tests;
