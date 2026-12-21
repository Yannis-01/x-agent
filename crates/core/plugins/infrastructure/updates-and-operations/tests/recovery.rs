//! Real plugin-route coverage for the local recovery report.

use agent_runtime_contracts::recovery::{
    RecoveryEvidence, RecoveryReport, RecoveryState, RecoveryStore, RecoveryStoreError,
    RuntimeStorageFault,
};
use agent_runtime_contracts::services::RecoveryStoreService;
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::Request,
    http::{HeaderMap, Method, StatusCode, header},
};
use codeagent_plugin_http_server::HttpServerPlugin;
use codeagent_plugin_updates_and_operations::{
    HTTP_ROUTES,
    recovery::{RecoveryEvidencePlugin, standalone_routes},
};
use cordis_plugin_sdk::{
    InjectSpec, Plugin, PluginRunContext, ResourceError, Runtime, ServiceVisibility,
    sdk::PropertyContextExt,
};
use core_contracts::RecoveryIssue;
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal};
use serde_json::{Value, json};
use std::{convert::Infallible, sync::Arc};
use tower::ServiceExt;

const REPORT: &str = "/api/v1/recovery/report";
const SUMMARY: &str = "/api/v1/recovery";

#[derive(Clone)]
struct FakeStore {
    report: RecoveryReport,
    fault: Option<RuntimeStorageFault>,
}

impl FakeStore {
    fn ready() -> Self {
        Self {
            report: report(),
            fault: None,
        }
    }

    fn corrupt() -> Self {
        Self {
            report: report(),
            fault: Some(RuntimeStorageFault::Corrupt),
        }
    }
}

impl RecoveryStore for FakeStore {
    fn scan_recovery(&self, schema: &str) -> Result<RecoveryReport, RecoveryStoreError> {
        assert_eq!(schema, "v1");
        if let Some(fault) = self.fault {
            return Err(RecoveryStoreError::RuntimeFault(fault));
        }
        Ok(self.report.clone())
    }

    fn scan_recovery_evidence(&self, schema: &str) -> Result<RecoveryEvidence, RecoveryStoreError> {
        assert_eq!(schema, "v1");
        if let Some(fault) = self.fault {
            return Err(RecoveryStoreError::RuntimeFault(fault));
        }
        Ok(RecoveryEvidence {
            report: self.report.clone(),
            unknown_side_effects: 1,
            unknown_side_effects_by_session: vec![("alpha".to_owned(), 1)],
        })
    }

    fn validate_turn_queue(&self) -> Result<(), RecoveryStoreError> {
        Ok(())
    }

    fn synchronize_session_recovery(&self, _: &str) -> Result<RecoveryReport, RecoveryStoreError> {
        Ok(self.report.clone())
    }

    fn runtime_fault(&self) -> Option<RuntimeStorageFault> {
        self.fault
    }
}

fn report() -> RecoveryReport {
    RecoveryReport {
        state: RecoveryState::RecoveryError,
        sessions_checked: 2,
        last_sequence_by_session: vec![("alpha".to_owned(), 3), ("beta".to_owned(), 1)],
        last_snapshot_by_session: Vec::new(),
        recoverable_turns: Vec::new(),
        issues: vec![RecoveryIssue {
            code: "event_version_incompatible".to_owned(),
            session_id: Some("alpha".to_owned()),
            sequence: Some(2),
            detail: "private database pathname".to_owned(),
        }],
    }
}

struct StorePlugin;

impl Plugin for StorePlugin {
    type Config = Arc<RecoveryStoreService>;
    type Input = Arc<RecoveryStoreService>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        "test.recovery.store"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        store: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(store.clone())?;
        Ok(())
    }
}

async fn start(store: FakeStore) -> (Runtime, Router) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let http = context
        .plugin(
            HttpServerPlugin::bind("127.0.0.1:0".parse().expect("loopback address"))
                .expect("reserve the loopback port"),
            (),
        )
        .await
        .expect("HTTP server plugin");
    http.ready().await.expect("HTTP server ready");
    let stores = context
        .plugin(StorePlugin, Arc::new(RecoveryStoreService::new(store)))
        .await
        .expect("recovery store plugin");
    stores.ready().await.expect("recovery store ready");
    let recovery = context
        .plugin(RecoveryEvidencePlugin, "v1".to_owned())
        .await
        .expect("recovery evidence plugin");
    recovery
        .ready()
        .await
        .expect("recovery evidence plugin ready");
    let router = context
        .reflect()
        .get::<HttpServerService>(ServiceVisibility::Published)
        .expect("HTTP service lookup")
        .expect("HTTP service published")
        .0
        .clone()
        .with_plugin_routes(Router::new());
    (runtime, router)
}

async fn request(
    router: &Router,
    path: &str,
    principal: Option<RequestPrincipal>,
    headers: &[(&'static str, &'static str)],
) -> (StatusCode, Value, HeaderMap) {
    let mut builder = Request::builder().method(Method::GET).uri(path);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let mut request = builder.body(Body::empty()).expect("valid request");
    if let Some(principal) = principal {
        request.extensions_mut().insert(principal);
    }
    let response = router
        .clone()
        .oneshot(request)
        .await
        .expect("route answers");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the body");
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body, headers)
}

#[tokio::test]
async fn report_route_requires_a_trusted_native_launcher() {
    let (_runtime, router) = start(FakeStore::ready()).await;
    let (status, body, headers) =
        request(&router, REPORT, Some(RequestPrincipal::Launcher), &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert_eq!(body["sessions_checked"], 2);
    assert_eq!(body["issues"], 1);
    assert_eq!(body["sessions"][0]["session_id"], "alpha");
    assert_eq!(
        body["sessions"][0]["issues"][0]["code"],
        "event_version_incompatible"
    );
    assert!(!body.to_string().contains("private database pathname"));

    for principal in [
        None,
        Some(RequestPrincipal::Device {
            owner_id: "ordinary".to_owned(),
        }),
    ] {
        let (status, body, _) = request(&router, REPORT, principal, &[]).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(
            body["error"]["message"],
            "a trusted native launcher is required"
        );
    }

    let (status, _, _) = request(
        &router,
        REPORT,
        Some(RequestPrincipal::Launcher),
        &[("origin", "http://127.0.0.1")],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, body, _) = request(&router, SUMMARY, None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "RecoveryError");
}

#[tokio::test]
async fn runtime_fault_preserves_the_maintenance_error() {
    let (_runtime, router) = start(FakeStore::corrupt()).await;
    for path in [SUMMARY, REPORT] {
        let (status, body, _) = request(&router, path, Some(RequestPrincipal::Launcher), &[]).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(
            body["error"]["message"],
            "primary storage requires maintenance"
        );
        assert_eq!(body["error"]["details"]["retryable"], false);
    }
}

#[tokio::test]
async fn declared_routes_answer_503_while_the_plugin_is_unmounted() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let http = context
        .plugin(
            HttpServerPlugin::bind("127.0.0.1:0".parse().expect("loopback address"))
                .expect("reserve the loopback port"),
            (),
        )
        .await
        .expect("HTTP server plugin");
    http.ready().await.expect("HTTP server ready");
    let service = context
        .reflect()
        .get::<HttpServerService>(ServiceVisibility::Published)
        .expect("HTTP service lookup")
        .expect("HTTP service published");
    service
        .declare_routes(HTTP_ROUTES)
        .expect("declare recovery routes");
    let router = service.0.clone().with_plugin_routes(Router::new());
    for path in [SUMMARY, REPORT] {
        let (status, body, _) = request(&router, path, Some(RequestPrincipal::Launcher), &[]).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(body["error"]["message"], "recovery evidence is unavailable");
    }
}

#[tokio::test]
async fn standalone_routes_preserve_the_composition_root_fallbacks() {
    let router = standalone_routes(
        Some(Arc::new(RecoveryStoreService::new(FakeStore::ready()))),
        "v1",
    );
    let (status, body, _) = request(&router, SUMMARY, None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "RecoveryError");
    let (status, body, _) = request(&router, REPORT, Some(RequestPrincipal::Launcher), &[]).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body["error"]["message"],
        "a trusted native launcher is required"
    );

    let empty = standalone_routes(None, "v1");
    let (status, body, _) = request(&empty, SUMMARY, None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"state":"Ready","sessions_checked":0,"issues":0,"recoverable_turns":0})
    );
}
