//! Network page API handler.

use super::store::NetworkStore;
use crate::inspector::server::{BoxFuture, PageHandler, PageRequest, PageResponse};
use serde_json::json;
use std::sync::Arc;

pub(crate) struct NetworkPage {
    store: Arc<NetworkStore>,
}

impl NetworkPage {
    pub(crate) fn new(store: Arc<NetworkStore>) -> Self {
        Self { store }
    }

    fn records(&self, request: &PageRequest) -> PageResponse {
        let query = request.query_value("q").unwrap_or_default();
        let limit = request.query_usize("limit").unwrap_or(200);
        let (total, records) = self.store.summaries(query, limit);
        PageResponse::json(&json!({
            "source": "agent-runtime/llm-request-pre-waterfall",
            "capacity": self.store.capacity,
            "total": total,
            "records": records,
        }))
    }

    fn detail(&self, path: &str) -> PageResponse {
        let id = path
            .trim_start_matches("records/")
            .parse::<u64>()
            .ok()
            .and_then(|id| self.store.detail(id));
        id.map_or_else(PageResponse::not_found, |detail| {
            PageResponse::json(&detail)
        })
    }

    async fn handle_inner(&self, request: PageRequest) -> PageResponse {
        match (request.method.as_str(), request.path.as_str()) {
            ("GET", "records") => self.records(&request),
            ("GET", path) if path.starts_with("records/") => self.detail(path),
            ("POST", "clear") => {
                self.store.clear();
                PageResponse::json(&json!({ "ok": true }))
            }
            ("GET", "meta") => PageResponse::json(&json!({
                "source": "agent-runtime/llm-request-pre-waterfall",
                "capacity": self.store.capacity,
                "note": "Inspector captures the model request pre-waterfall and LLM events, not TLS wire bytes.",
            })),
            _ => PageResponse::not_found(),
        }
    }
}

impl PageHandler for NetworkPage {
    fn handle(&self, request: PageRequest) -> BoxFuture<'_, PageResponse> {
        Box::pin(self.handle_inner(request))
    }
}
