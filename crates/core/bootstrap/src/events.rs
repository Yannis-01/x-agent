//! SSE 与 WebSocket 事件连接的宿主传输适配，以及它们共用的持久事件读取器。
//!
//! `GET /api/v1/sessions/{session_id}/events` 的协议转换与分页读取已经迁入
//! `codeagent-plugin-sdk-integration`；这里只保留宿主访问控制、连接生命周期和
//! 会话隔离写入等传输适配能力。

use crate::ServerState;
use axum::http::HeaderMap;
pub(crate) use codeagent_plugin_sdk_integration::plugin::session_events::{
    EventReadError, EventReader, QuarantineHandler, QuarantineOutcome,
};

pub(crate) mod agent_kernel_sink;
mod backend;
mod controls;
pub(crate) mod http_plugin;
mod sse_bus;
mod subscriptions;
mod transient;

#[cfg(test)]
#[path = "../tests/unit/events/tests.rs"]
mod tests;

pub(crate) use backend::{EventReadPlugin, EventReadService};
pub(crate) use subscriptions::{stream_events_browser_websocket, stream_events_websocket};
pub(crate) use transient::TransientHub;

pub(crate) use sse_bus::{stream_global_events, stream_instance_events};

/// 宿主访问中间件之外的连接入口复用同一读取判定。
pub(crate) fn authorize_reader(
    state: &ServerState,
    headers: &HeaderMap,
) -> Result<(), EventReadError> {
    if state.allows_read(headers) {
        return Ok(());
    }
    Err(EventReadError::Unauthorized)
}
