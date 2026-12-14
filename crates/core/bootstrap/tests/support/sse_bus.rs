//! Mount the production event bridge without a business database.

use crate::{ServerState, service::builtin_runtime::BuiltinRuntime};
use axum::{
    Router,
    body::{Body, BodyDataStream},
    extract::{Request, State},
    http::StatusCode,
    middleware::Next,
    response::Response,
};
use core_contracts::{VerifiedEventPage, VerifiedEventReadError, VerifiedEventReader};
use core_runtime_services::http_server::RequestPrincipal;
use futures_util::StreamExt;
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::time::timeout;
use tower::ServiceExt;

const DEADLINE: Duration = Duration::from_secs(5);

/// 会话分页不参与 SSE 夹具；提供空读取器只满足事件 HTTP 组件的代次依赖。
struct NoopReader;

impl VerifiedEventReader for NoopReader {
    fn event_head(&self, _: &str) -> Result<Option<i64>, VerifiedEventReadError> {
        Ok(None)
    }

    fn event_position_exists(&self, _: &str, _: i64) -> Result<bool, VerifiedEventReadError> {
        Ok(false)
    }

    fn read_verified_events(
        &self,
        _: &str,
        _: i64,
        _: usize,
    ) -> Result<VerifiedEventPage, VerifiedEventReadError> {
        Ok(VerifiedEventPage::Page(Vec::new()))
    }
}

/// 与宿主访问中间件一致，把已鉴别的身份写入请求扩展。
async fn identify_principal(
    State(state): State<ServerState>,
    mut request: Request,
    next: Next,
) -> Response {
    if let Some(identity) =
        state.identify(request.headers(), crate::device_credentials::TokenScope::Read)
    {
        request
            .extensions_mut()
            .insert(RequestPrincipal::from(&identity));
    }
    next.run(request).await
}

pub(crate) async fn mount(state: &mut ServerState) -> BuiltinRuntime {
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, core_runtime_services::event_scopes::EventScopesService>(
            crate::service::event_scopes::EventScopesPlugin,
            (),
        )
        .await
        .unwrap();
    crate::mount_sse_event_bus(&mut runtime).await.unwrap();
    state.bind_lifecycle_context(runtime.context());
    runtime
}

/// 事件 HTTP 夹具持有的运行时和插件句柄；显式退役可释放文件数据库连接。
pub(crate) struct MountedEvents {
    #[allow(dead_code)]
    pub(crate) runtime: cordis_rs::Runtime,
    pub(crate) host: cordis_plugin_sdk::FiberHandle,
    pub(crate) reader: cordis_plugin_sdk::FiberHandle,
    pub(crate) adapter: cordis_plugin_sdk::FiberHandle,
}

pub(crate) async fn open(
    app: &Router,
    path: &str,
    cursor: Option<&str>,
    bearer: Option<&str>,
) -> BodyDataStream {
    let mut request = Request::builder().uri(path);
    if let Some(cursor) = cursor {
        request = request.header("last-event-id", cursor);
    }
    if let Some(bearer) = bearer {
        request = request.header("authorization", bearer);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "text/event-stream; charset=utf-8"
    );
    response.into_body().into_data_stream()
}

pub(crate) async fn next_event(
    body: &mut BodyDataStream,
    expected_type: &str,
) -> (Option<String>, Value) {
    timeout(DEADLINE, async {
        loop {
            let frame = body
                .next()
                .await
                .expect("SSE disconnected before receiving expected event")
                .unwrap();
            let frame = std::str::from_utf8(&frame).unwrap();
            let kind = frame.lines().find_map(|line| line.strip_prefix("event: "));
            let data = frame.lines().find_map(|line| line.strip_prefix("data: "));
            if data.is_none() {
                continue;
            }
            if kind == Some(expected_type) {
                let cursor = frame.lines().find_map(|line| line.strip_prefix("id: "));
                let data = frame
                    .lines()
                    .find_map(|line| line.strip_prefix("data: "))
                    .expect("SSE frame must contain the event payload");
                return (
                    cursor.map(str::to_owned),
                    serde_json::from_str(data).unwrap(),
                );
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("SSE did not deliver {expected_type}"))
}

/// Exercise event endpoints through their production HTTP plugin registration.
pub(crate) async fn router(state: ServerState) -> (MountedEvents, Router) {
    let runtime = cordis_rs::Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let reader: Arc<dyn VerifiedEventReader> = state
        .storage
        .clone()
        .map(|store| Arc::new(store) as Arc<dyn VerifiedEventReader>)
        .unwrap_or_else(|| Arc::new(NoopReader));
    let host = ctx
        .plugin(
            codeagent_plugin_http_server::HttpServerPlugin::bind("127.0.0.1:0".parse().unwrap())
                .unwrap(),
            (),
        )
        .await
        .unwrap();
    host.ready().await.unwrap();
    let reader = ctx
        .plugin(
            crate::events::EventReadPlugin,
            reader,
        )
        .await
        .unwrap();
    reader.ready().await.unwrap();
    let adapter = ctx
        .plugin(
            crate::events::http_plugin::Plugin,
            crate::events::http_plugin::config(state.clone()),
        )
        .await
        .unwrap();
    adapter.ready().await.unwrap();
    let principal_state = state.clone();
    let app = ctx
        .get::<core_runtime_services::http_server::HttpServerService>()
        .unwrap()
        .call(|service, _| service.0.clone().with_plugin_routes(crate::router(state)))
        .unwrap()
        .layer(axum::middleware::from_fn_with_state(
            principal_state,
            identify_principal,
        ));
    (
        MountedEvents {
            runtime,
            host,
            reader,
            adapter,
        },
        app,
    )
}
