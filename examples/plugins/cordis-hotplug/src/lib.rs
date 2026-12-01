pub mod plugin;
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use cordis_rs::{
    Runtime,
    sdk::{ServiceSlot, SwapError},
};
use plugin::{Metrics, Tool};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{Arc, atomic::Ordering};

#[derive(Clone)]
pub struct App {
    slot: ServiceSlot<Tool>,
    metrics: Arc<Metrics>,
    origin: Arc<str>,
}
impl App {
    pub fn new(executor: tokio::runtime::Handle, origin: impl Into<Arc<str>>) -> Self {
        let runtime = Runtime::new(executor);
        Self {
            slot: ServiceSlot::new(runtime.context()),
            metrics: Arc::default(),
            origin: origin.into(),
        }
    }
    pub async fn close(&self) {
        self.slot.close().await;
    }
    fn authorize(&self, headers: &HeaderMap) -> Result<(), Failure> {
        if headers
            .get("origin")
            .is_some_and(|origin| origin.to_str().ok() != Some(&self.origin))
        {
            return Err(Failure(StatusCode::FORBIDDEN, "请从本机实验台操作。"));
        }
        Ok(())
    }
    pub fn snapshot(&self) -> Value {
        let (status, version) = loop {
            let status = self.slot.status();
            let lease = self.slot.lease().ok();
            let after = self.slot.status();
            let provider = status.active().map(|fiber| fiber.fiber_id);
            if status.revision() == after.revision()
                && provider == after.active().map(|fiber| fiber.fiber_id)
                && provider == lease.as_ref().and_then(|lease| lease.provider())
            {
                break (status, lease.map(|tool| tool.version));
            }
        };
        json!({"pid":std::process::id(), "revision":status.revision(), "version":version,
            "active": status.active().map(|fiber|format!("{:?}",fiber.fiber_id)),
            "retiring":status.retiring().len(), "resources":self.metrics.resources.load(Ordering::SeqCst),
            "retired":self.metrics.retired.load(Ordering::SeqCst), "calls":self.metrics.calls.load(Ordering::SeqCst)})
    }
}
pub fn router(app: App) -> Router {
    Router::new()
        .route(
            "/",
            get(|| async { Html(include_str!("../ui/index.html")) }),
        )
        .route(
            "/api/state",
            get(|State(app): State<App>| async move { Json(app.snapshot()) }),
        )
        .route("/api/enable", post(enable))
        .route("/api/disable", post(disable))
        .route("/api/invoke", post(invoke))
        .with_state(app)
}
struct Failure(StatusCode, &'static str);
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error":self.1}))).into_response()
    }
}
impl From<SwapError> for Failure {
    fn from(error: SwapError) -> Self {
        match error {
            SwapError::Conflict { .. } => Self(StatusCode::CONFLICT, "版本修订已变化，请重试。"),
            _ => Self(
                StatusCode::UNPROCESSABLE_ENTITY,
                "候选插件未激活；原路由保持不变。",
            ),
        }
    }
}
#[derive(Deserialize)]
struct Enable {
    version: u8,
    expected_revision: u64,
}
async fn enable(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Enable>,
) -> Result<Json<Value>, Failure> {
    app.authorize(&headers)?;
    if !(1..=3).contains(&input.version) {
        return Err(Failure(StatusCode::BAD_REQUEST, "请选择实验台提供的版本。"));
    }
    app.slot
        .replace(
            input.expected_revision,
            plugin::prepare(input.version, app.metrics.clone()),
        )
        .await?;
    Ok(Json(app.snapshot()))
}
#[derive(Deserialize)]
struct Disable {
    expected_revision: u64,
}
async fn disable(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Disable>,
) -> Result<Json<Value>, Failure> {
    app.authorize(&headers)?;
    app.slot.disable(input.expected_revision)?;
    Ok(Json(app.snapshot()))
}
#[derive(Deserialize)]
struct Invoke {
    text: String,
    #[serde(default)]
    delay_ms: u64,
}
struct Call(Arc<Metrics>);
impl Drop for Call {
    fn drop(&mut self) {
        self.0.calls.fetch_sub(1, Ordering::SeqCst);
    }
}
async fn invoke(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Invoke>,
) -> Result<Json<Value>, Failure> {
    app.authorize(&headers)?;
    if input.text.len() > 4096 || input.delay_ms > 8000 {
        return Err(Failure(
            StatusCode::BAD_REQUEST,
            "文本或延迟超出实验台限制。",
        ));
    }
    let lease = app.slot.lease().map_err(|_| {
        Failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "插件已停用，当前没有可调用的工具。",
        )
    })?;
    app.metrics.calls.fetch_add(1, Ordering::SeqCst);
    let _call = Call(app.metrics.clone());
    let version = lease.version;
    let fiber = format!("{:?}", lease.provider().unwrap());
    let result = lease
        .call_async(|tool| tool.execute(input.text, input.delay_ms))
        .await;
    Ok(Json(
        json!({"version":version,"fiber":fiber,"result":result,"pid":std::process::id()}),
    ))
}

#[cfg(test)]
#[path = "../tests/unit/hotplug.rs"]
mod tests;
