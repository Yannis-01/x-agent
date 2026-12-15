//! An in-flight preview is scoped to one boot and run. It never becomes a message.
use super::LocalAccess;
use crate::ServerState;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use codeagent_plugin_sdk_integration::sse_event_bus::{AcceptedProgress, SseEventBusService};
use core_runtime_services::runtime_public_events::RuntimePublicEvent;
use serde::Serialize;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const RUNS: usize = 64;
const TEXT_BYTES: usize = 128 * 1024;
const MAX_PARTS: usize = 128;

#[derive(Clone, Default)]
pub(crate) struct LiveProgress(Arc<Mutex<HashMap<(String, String), Draft>>>);
#[derive(Clone, Serialize)]
struct Draft {
    #[serde(skip)]
    touched: Instant,
    message_id: String,
    parts: Vec<Text>,
    tools: Vec<Tool>,
    truncated: bool,
}
#[derive(Clone, Serialize)]
struct Text {
    id: String,
    text: String,
}
#[derive(Clone, Serialize)]
struct Tool {
    call_id: String,
    name: String,
    bytes: u64,
    lines: u64,
    finished: bool,
}

impl Draft {
    fn new(message: &str) -> Self {
        Self {
            touched: Instant::now(),
            message_id: message.to_owned(),
            parts: Vec::new(),
            tools: Vec::new(),
            truncated: false,
        }
    }
    fn text(&mut self, id: &str, text: &str, replace: bool) {
        let i = match self.parts.iter().position(|part| part.id == id) {
            Some(i) => i,
            None if self.parts.len() < MAX_PARTS => {
                self.parts.push(Text {
                    id: id.to_owned(),
                    text: String::new(),
                });
                self.parts.len() - 1
            }
            None => {
                self.truncated = true;
                return;
            }
        };
        if replace {
            self.parts[i].text.clear();
        }
        let used: usize = self.parts.iter().map(|p| p.text.len()).sum();
        let mut n = text.len().min(TEXT_BYTES.saturating_sub(used));
        while !text.is_char_boundary(n) {
            n -= 1;
        }
        self.truncated |= n < text.len();
        self.parts[i].text.push_str(&text[..n]);
    }
}

impl LiveProgress {
    fn change(&self, session: &str, run: &str, message: &str, apply: impl FnOnce(&mut Draft)) {
        if [session, run, message]
            .iter()
            .any(|s| s.is_empty() || s.len() > 512)
        {
            return;
        }
        let Ok(mut views) = self.0.lock() else { return };
        let key = (session.to_owned(), run.to_owned());
        if views.len() >= RUNS
            && !views.contains_key(&key)
            && let Some(oldest) = views
                .iter()
                .min_by_key(|(_, v)| v.touched)
                .map(|(k, _)| k.clone())
        {
            views.remove(&oldest);
        }
        let draft = views.entry(key).or_insert_with(|| Draft::new(message));
        if draft.message_id != message {
            *draft = Draft::new(message);
        }
        draft.touched = Instant::now();
        apply(draft)
    }

    pub(super) fn bind(&self, bus: &SseEventBusService) -> std::io::Result<()> {
        let views = self.clone();
        if !bus.bind_progress(move |event| views.accepted(event)) {
            return Err(std::io::Error::other("duplicate progress binding"));
        }
        Ok(())
    }

    fn accepted(&self, event: AcceptedProgress<'_>) {
        match event {
            AcceptedProgress::Chunk(e)
                if matches!(e.field, ev::LlmChunkField::Text) && e.part_id.len() <= 512 =>
            {
                self.change(
                    e.session_id.as_str(),
                    &e.run_id.to_string(),
                    &e.message_id,
                    |v| v.text(&e.part_id, &e.chunk, false),
                );
            }
            AcceptedProgress::Block(e) if e.block.part_id.len() <= 512 => {
                let block = &e.block;
                self.change(
                    e.session_id.as_str(),
                    &e.run_id.to_string(),
                    &block.message_id,
                    |v| match &block.content {
                        ev::LlmBlockContent::Text { text, .. } => {
                            v.text(&block.part_id, text, true)
                        }
                        ev::LlmBlockContent::Tool { call_id, tool, .. }
                            if call_id.len() <= 512 && tool.len() <= 512 =>
                        {
                            if !v.tools.iter().any(|t| t.call_id == *call_id)
                                && v.tools.len() < MAX_PARTS
                            {
                                v.tools.push(Tool {
                                    call_id: call_id.clone(),
                                    name: tool.clone(),
                                    bytes: 0,
                                    lines: 0,
                                    finished: false,
                                });
                            }
                        }
                        _ => {}
                    },
                );
            }
            AcceptedProgress::ToolCompleted(e) => {
                if let Ok(mut views) = self.0.lock()
                    && let Some(v) =
                        views.get_mut(&(e.session_id.to_string(), e.run_id.to_string()))
                    && v.message_id == e.block.message_id
                    && let Some(t) = v.tools.iter_mut().find(|t| t.call_id == e.call_id)
                {
                    t.finished = true;
                }
            }
            _ => {}
        }
    }

    pub(super) fn record(&self, event: &RuntimePublicEvent) {
        if let RuntimePublicEvent::ToolProgress(e) = event
            && let Ok(mut views) = self.0.lock()
        {
            for ((sid, _), v) in views.iter_mut() {
                if sid != e.session_id.as_str() || v.message_id != e.message_id {
                    continue;
                }
                if let Some(t) = v
                    .tools
                    .iter_mut()
                    .find(|t| !t.finished && t.call_id == e.call_id)
                {
                    t.bytes = t.bytes.max(e.byte_count);
                    t.lines = t.lines.max(e.line_count);
                    v.touched = Instant::now();
                }
            }
        }
    }
    fn get(&self, sid: &str, run: Option<&str>) -> Option<Draft> {
        let mut views = self.0.lock().ok()?;
        views.retain(|(s, _), v| {
            (s != sid || run.is_some()) && v.touched.elapsed() < Duration::from_secs(1800)
        });
        views.get(&(sid.to_owned(), run?.to_owned())).cloned()
    }
}

pub(super) async fn read(
    State(state): State<ServerState>,
    Extension(access): Extension<LocalAccess>,
    Path(sid): Path<String>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    tokio::task::spawn_blocking(move || {
        if !access.can_read(&headers, &sid) {
            return Err(StatusCode::NOT_FOUND);
        }
        let runtime = state
            .agent_runtime()
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let run = runtime
            .api
            .active_run(&core_contracts::SessionId::new(sid.clone()))
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            .map(|id| id.to_string());
        let draft = state.host.live_progress.get(&sid, run.as_deref());
        if !access.can_read(&headers, &sid) {
            return Err(StatusCode::NOT_FOUND);
        }
        Ok((
            [(header::CACHE_CONTROL, "private, no-store")],
            Json(serde_json::json!({"run_id":run,"draft":draft})),
        )
            .into_response())
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
}
#[cfg(test)]
#[path = "../../tests/unit/service/live_progress.rs"]
mod tests;
