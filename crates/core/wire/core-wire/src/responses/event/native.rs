use crate::events::event::EventView;
use serde::Serialize;

#[derive(Serialize)]
pub struct EventBatchResponse {
    pub session_id: String,
    pub events: Vec<EventView>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}
