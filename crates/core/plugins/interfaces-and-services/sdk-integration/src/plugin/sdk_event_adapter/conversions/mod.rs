//! 登记需要自定义映射的 SDK 事件。
mod server;

use core_contracts::sse_event::ServerEvent;
use core_wire::events::event::Event;

type Convert = fn(&ServerEvent) -> serde_json::Result<Event>;

pub(super) fn rule(source: &str) -> Option<Convert> {
    match source {
        "server.heartbeat" => {
            Some(|event| server::heartbeat(event).map(Event::EventServerHeartbeat))
        }
        _ => None,
    }
}
