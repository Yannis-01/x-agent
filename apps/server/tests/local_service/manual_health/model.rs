//! 本机模型检查只向配置端点发送定长合成输入。

use super::*;
use axum::{
    Json, Router, http::HeaderMap, http::StatusCode, response::IntoResponse, routing::post,
};
use codeagent_plugin_configuration_and_feature_flags::Profile;
use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use codeagent_plugin_model_providers::LoopbackModelProvider;
use core_bootstrap::mock_runtime::agent_loop::TextOperation;
use serde_json::json;
use tokio::{net::TcpListener, sync::mpsc};

const MODEL: &str = "fixture-private-model";
const KEY: &str = "fixture-model-credential-for-health";
const POST: &str = "/api/v1/status/health-check";

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn manual_health_probes_only_the_fixed_loopback_model() {
    let directory = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind(loopback()).await.unwrap();
    let model_address = listener.local_addr().unwrap();
    let (sent, mut probes) = mpsc::unbounded_channel();
    let (mode, modes) = tokio::sync::watch::channel(0);
    let model = tokio::spawn(async move {
        let router = Router::new().route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let sent = sent.clone();
                let mode = *modes.borrow();
                async move {
                    let auth = headers.get("authorization").unwrap().to_str().unwrap().to_owned();
                    sent.send((auth, body)).unwrap();
                    match mode {
                        0 => Json(json!({
                            "choices":[{"message":{"role":"assistant","content":"private reply"}, "finish_reason":"stop"}],
                            "usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}
                        })).into_response(),
                        1 => (StatusCode::BAD_GATEWAY, "private provider failure").into_response(),
                        _ => std::future::pending().await,
                    }
                }
            }),
        );
        axum::serve(listener, router).await.unwrap();
    });
    let profile = Profile::from_yaml(
        "health-probe",
        "runtime:\n  health_probe_deadline_seconds: 1\n",
    )
    .unwrap();
    let service = LocalService::open_with_profile(directory.path(), loopback(), TOKEN, &profile)
        .await
        .unwrap();
    let gateway = service.artifact_gateway();
    let address = service.local_addr().unwrap();
    let provider = LoopbackModelProvider::new(model_address, MODEL, Some(KEY))
        .unwrap()
        .with_text_tools(vec![TextOperation::Uppercase]);
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(
        service.serve_with_loopback_model(provider, gateway, None, async {
            let _ = stopped.await;
        }),
    );
    let headers = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
    let passive = get(address, "/api/v1/status", &headers).await;
    assert!(passive.starts_with("HTTP/1.1 200"), "{passive}");
    assert!(matches!(
        probes.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));

    for (mode_value, expected) in [(0, "healthy"), (1, "unavailable"), (2, "timed_out")] {
        mode.send(mode_value).unwrap();
        let response = request(address, "POST", POST, &headers, "{}").await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        let report: Value =
            serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(report["external_dependencies"], "not_checked");
        assert_eq!(report["model_dependency"], expected);
        for private in [
            MODEL,
            KEY,
            "private reply",
            "private provider failure",
            &model_address.to_string(),
        ] {
            assert!(!response.contains(private));
        }
        let (auth, body) = timeout(Duration::from_secs(2), probes.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(auth, format!("Bearer {KEY}"));
        assert_eq!(body["model"], MODEL);
        assert_eq!(body["messages"], json!([{"role":"user", "content":"OK"}]));
        assert_eq!(body["max_tokens"], 1);
        assert!(
            body.get("tools").is_none() && body.get("tool_choice").is_none(),
            "{body}"
        );
    }
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
    model.abort();
}
