//! Loopback HTTP host, page registry and page API dispatch.

use crate::inspector::assets::SHELL;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderValue, Method, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{any, get},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    future::Future,
    io,
    net::{Ipv4Addr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex, RwLock},
};
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};

pub(crate) type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Request routed below `/api/pages/<id>`.
pub(crate) struct PageRequest {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) query: Vec<(String, String)>,
}

impl PageRequest {
    pub(crate) fn query_value(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub(crate) fn query_usize(&self, name: &str) -> Option<usize> {
        self.query_value(name)?.parse().ok()
    }
}

/// Response returned by a page handler.
pub(crate) struct PageResponse {
    pub(crate) status: u16,
    pub(crate) content_type: &'static str,
    pub(crate) body: Vec<u8>,
}

impl PageResponse {
    pub(crate) fn new(status: u16, content_type: &'static str, body: Vec<u8>) -> Self {
        Self {
            status,
            content_type,
            body,
        }
    }

    pub(crate) fn json(value: &Value) -> Self {
        let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
        Self::new(200, "application/json; charset=utf-8", body)
    }

    pub(crate) fn not_found() -> Self {
        Self::new(404, "text/plain; charset=utf-8", b"not found".to_vec())
    }
}

/// Async dispatcher owned by a page plugin.
pub(crate) trait PageHandler: Send + Sync {
    fn handle(&self, request: PageRequest) -> BoxFuture<'_, PageResponse>;
}

/// One registered page.
pub(crate) struct Page {
    id: String,
    title: String,
    description: String,
    ui: &'static str,
    handler: Arc<dyn PageHandler>,
}

impl Page {
    pub(crate) fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        description: impl Into<String>,
        ui: &'static str,
        handler: Arc<dyn PageHandler>,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            description: description.into(),
            ui,
            handler,
        }
    }
}

/// Running inspector host. Cloned handles share the same server and registry.
pub(crate) struct InspectorHost {
    pages: RwLock<BTreeMap<String, Page>>,
    base_url: String,
    shutdown: Mutex<Option<oneshot::Sender<()>>>,
    task: Mutex<Option<JoinHandle<()>>>,
    /// Small bounded history served by the shell to keep page navigation stable.
    visits: Mutex<VecDeque<String>>,
}

impl InspectorHost {
    /// Bind the loopback listener and spawn the HTTP server.
    pub(crate) async fn start(port: u16, pages: Vec<Page>) -> io::Result<Arc<Self>> {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let listener = TcpListener::bind(addr).await.map_err(io::Error::other)?;
        let addr = listener.local_addr().map_err(io::Error::other)?;
        let mut registry = BTreeMap::new();
        for page in pages {
            if registry.insert(page.id.clone(), page).is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "inspector page ids must be unique",
                ));
            }
        }
        let host = Arc::new(Self {
            pages: RwLock::new(registry),
            base_url: format!("http://{addr}"),
            shutdown: Mutex::new(None),
            task: Mutex::new(None),
            visits: Mutex::new(VecDeque::new()),
        });
        let (shutdown, stopped) = oneshot::channel();
        *host
            .shutdown
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(shutdown);
        let app = router(Arc::clone(&host));
        let task = tokio::spawn(async move {
            let server = axum::serve(listener, app).with_graceful_shutdown(async {
                let _ = stopped.await;
            });
            if let Err(error) = server.await {
                eprintln!("CodeAgent inspector server stopped: {error}");
            }
        });
        *host
            .task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(task);
        Ok(host)
    }

    /// Base URL of the running server.
    pub(crate) fn base_url(&self) -> String {
        self.base_url.clone()
    }

    /// Signal shutdown and wait for the server task.
    pub(crate) async fn stop(&self) {
        let shutdown = self
            .shutdown
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(shutdown) = shutdown {
            let _ = shutdown.send(());
        }
        let task = self
            .task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(task) = task {
            let _ = task.await;
        }
    }

    fn page_view(&self, id: &str) -> Option<PageView> {
        let pages = self
            .pages
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let page = pages.get(id)?;
        Some(PageView {
            ui: page.ui,
            handler: Arc::clone(&page.handler),
        })
    }

    fn index(&self) -> Vec<Value> {
        self.pages
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .map(|page| {
                json!({
                    "id": page.id,
                    "title": page.title,
                    "description": page.description,
                    "url": format!("/pages/{}", page.id),
                })
            })
            .collect()
    }

    fn remember(&self, id: &str) {
        let mut visits = self
            .visits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        visits.retain(|visit| visit != id);
        visits.push_front(id.to_owned());
        visits.truncate(16);
    }
}

#[derive(Clone)]
struct PageView {
    ui: &'static str,
    handler: Arc<dyn PageHandler>,
}

fn router(host: Arc<InspectorHost>) -> Router {
    Router::new()
        .route("/", get(shell))
        .route("/api/pages", get(list_pages))
        .route("/pages/{id}", get(page_document))
        .route("/api/pages/{id}", any(page_root))
        .route("/api/pages/{id}/{*path}", any(page_api))
        .with_state(host)
}

async fn shell() -> Html<&'static str> {
    Html(SHELL)
}

async fn list_pages(State(host): State<Arc<InspectorHost>>) -> Json<Value> {
    Json(json!({ "pages": host.index() }))
}

async fn page_document(State(host): State<Arc<InspectorHost>>, Path(id): Path<String>) -> Response {
    match host.page_view(&id) {
        Some(page) => Html(page.ui).into_response(),
        None => (StatusCode::NOT_FOUND, "unknown inspector page").into_response(),
    }
}

async fn page_root(
    State(host): State<Arc<InspectorHost>>,
    Path(id): Path<String>,
    method: Method,
    Query(query): Query<BTreeMap<String, String>>,
) -> Response {
    dispatch(host, id, String::new(), method, query).await
}

async fn page_api(
    State(host): State<Arc<InspectorHost>>,
    Path((id, path)): Path<(String, String)>,
    method: Method,
    Query(query): Query<BTreeMap<String, String>>,
) -> Response {
    dispatch(host, id, path, method, query).await
}

async fn dispatch(
    host: Arc<InspectorHost>,
    id: String,
    path: String,
    method: Method,
    query: BTreeMap<String, String>,
) -> Response {
    let Some(page) = host.page_view(&id) else {
        return (StatusCode::NOT_FOUND, "unknown inspector page").into_response();
    };
    host.remember(&id);
    let request = PageRequest {
        method: method.as_str().to_owned(),
        path,
        query: query.into_iter().collect(),
    };
    let reply = page.handler.handle(request).await;
    let status = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut response = (status, reply.body).into_response();
    if let Ok(value) = HeaderValue::from_str(reply.content_type) {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    response
}

#[cfg(test)]
#[path = "../../tests/unit/inspector/server.rs"]
mod tests;
