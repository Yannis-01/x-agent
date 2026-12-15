//! 签名 WASI 文本能力经真实模型与 HTTP Turn 完成往返。

use super::*;
use axum::{Json, Router, routing::post};
use codeagent_plugin_configuration_and_feature_flags::Profile;
use codeagent_plugin_extension_management::TrustedKeyRing;
use codeagent_plugin_model_providers::LoopbackModelProvider;
use core_bootstrap::mock_runtime::agent_loop::TextOperation;
use core_bootstrap::{WasiTextBinding, WasiTextGateway, install_local_plugin};
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

#[path = "../support/wasi_component.rs"]
mod wasi_component;
use wasi_component::signed_configured_wasi_fixture;

const UPPERCASE_REPLY: &str = "uppercase component result";
const COUNT_REPLY: &str = "count component result";

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn installed_wasi_components_dispatch_the_exact_configured_capabilities() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let mut trust = TrustedKeyRing::default();
    trust
        .insert(
            "fixture",
            SigningKey::from_bytes(&[0x23; 32])
                .verifying_key()
                .to_bytes(),
        )
        .unwrap();
    for (plugin_id, version, names, reply) in [
        (
            "fixture.upper",
            "1.0.0",
            &["uppercase"][..],
            UPPERCASE_REPLY,
        ),
        (
            "fixture.count",
            "1.0.0",
            &["count_characters"][..],
            COUNT_REPLY,
        ),
        (
            "fixture.multi",
            "1.0.0",
            &["uppercase", "count_characters"][..],
            "shared component",
        ),
        (
            "fixture.multi",
            "2.0.0",
            &["uppercase", "count_characters"][..],
            "other edition",
        ),
    ] {
        let archive = data.join(format!("{plugin_id}-{version}.zip"));
        std::fs::write(&archive, signed_fixture(plugin_id, version, names, reply)).unwrap();
        install_local_plugin(data, &archive, &trust).unwrap();
    }

    let upper = || WasiTextBinding::parse("uppercase=fixture.upper@1.0.0").unwrap();
    let count_binding = || WasiTextBinding::parse("count_characters=fixture.count@1.0.0").unwrap();
    let service = LocalService::open_with_installed_plugins(
        data,
        loopback(),
        TOKEN,
        &Profile::default(),
        trust,
    )
    .await
    .unwrap();
    assert!(
        service
            .load_wasi_text_tools(&[
                WasiTextBinding::parse("count_characters=fixture.upper@1.0.0").unwrap()
            ])
            .is_err()
    );
    assert!(
        service
            .load_wasi_text_tools(&[
                WasiTextBinding::parse("uppercase=fixture.upper@2.0.0").unwrap()
            ])
            .is_err()
    );
    assert!(service.load_wasi_text_tools(&[upper(), upper()]).is_err());
    let catalog = service
        .load_wasi_text_tools(&[upper(), count_binding()])
        .unwrap();
    let fingerprint = catalog.fingerprint().unwrap();
    assert_eq!(
        service
            .load_wasi_text_tools(&[count_binding(), upper()])
            .unwrap()
            .fingerprint(),
        Some(fingerprint)
    );
    assert_ne!(
        service
            .load_wasi_text_tools(&[upper()])
            .unwrap()
            .fingerprint(),
        Some(fingerprint)
    );
    assert!(
        service
            .load_wasi_text_tools(&[
                WasiTextBinding::parse("uppercase=fixture.multi@1.0.0").unwrap(),
                WasiTextBinding::parse("count_characters=fixture.multi@1.0.0").unwrap(),
            ])
            .is_ok()
    );
    assert!(
        service
            .load_wasi_text_tools(&[
                WasiTextBinding::parse("uppercase=fixture.multi@1.0.0").unwrap(),
                WasiTextBinding::parse("count_characters=fixture.multi@2.0.0").unwrap(),
            ])
            .is_err()
    );
    let model_listener = tokio::net::TcpListener::bind(loopback()).await.unwrap();
    let model_address = model_listener.local_addr().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let router = Router::new().route("/v1/chat/completions", post(move |Json(input): Json<Value>| {
        let count = count.clone();
        async move {
            let step = count.fetch_add(1, Ordering::AcqRel);
            assert_eq!(input["tools"].as_array().unwrap().len(), 2);
            assert_eq!(input["tools"][0]["function"]["name"], "uppercase");
            assert_eq!(input["tools"][1]["function"]["name"], "count_characters");
            if step > 0 {
                let messages = input["messages"].as_array().unwrap();
                let (expected_reply, call) = if step == 1 { (UPPERCASE_REPLY, "wasi-upper") }
                    else { (COUNT_REPLY, "wasi-count") };
                assert_eq!(messages.last().unwrap()["content"], expected_reply);
                assert_eq!(messages.last().unwrap()["tool_call_id"], call);
            }
            let (finish_reason, message) = if step < 2 {
                let (operation, id) = if step == 0 { ("uppercase", "wasi-upper") }
                    else { ("count_characters", "wasi-count") };
                ("tool_calls", json!({"role":"assistant","content":null,"tool_calls":[{
                    "id":id,"type":"function","function":{"name":operation,"arguments":r#"{"text":"echo"}"#}
                }]}))
            } else {
                ("stop", json!({"role":"assistant","content":"WASI 完成"}))
            };
            Json(json!({
                "choices":[{"index":0,"finish_reason":finish_reason,"message":message}],
                "usage":{"prompt_tokens":2,"completion_tokens":2,"total_tokens":4}
            }))
        }
    }));
    let model = tokio::spawn(async move { axum::serve(model_listener, router).await.unwrap() });
    let provider = LoopbackModelProvider::new(model_address, "fixture", None)
        .unwrap()
        .with_text_tools(vec![
            TextOperation::Uppercase,
            TextOperation::CountCharacters,
        ])
        .with_tool_fingerprint(fingerprint);
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_with_model(
        provider,
        WasiTextGateway::new(NoTools, catalog),
        async {
            let _ = stopped.await;
        },
    ));
    let authorized = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
    assert!(
        request(
            addr,
            "POST",
            "/api/v1/sessions",
            &authorized,
            r#"{"session_id":"wasi"}"#
        )
        .await
        .starts_with("HTTP/1.1 201")
    );
    assert!(request(addr, "POST", "/api/v1/sessions/wasi/turns", &authorized,
        r#"{"request_id":"r","idempotency_key":"k","input":"call WASI","client_capabilities":[]}"#)
        .await.starts_with("HTTP/1.1 202"));
    timeout(Duration::from_secs(8), async {
        loop {
            let response = get(addr, "/api/v1/sessions/wasi/events", &authorized).await;
            assert!(!response.contains("TurnFailed"), "{response}");
            if response.contains("TurnCompleted") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
    model.abort();
    assert_eq!(calls.load(Ordering::Acquire), 3);
}

#[path = "wasi_tool/memory.rs"]
mod memory;

#[path = "wasi_tool/live_memory.rs"]
mod live_memory;

#[path = "wasi_tool/admin_client.rs"]
mod admin_client;
#[path = "wasi_tool/dependency_log.rs"]
mod dependency_log;
#[path = "wasi_tool/emergency_revocation.rs"]
mod emergency_revocation;
#[path = "wasi_tool/health.rs"]
mod health;
#[path = "wasi_tool/live.rs"]
mod live;
#[path = "wasi_tool/maintenance_admin.rs"]
mod maintenance_admin;
#[path = "wasi_tool/revocation.rs"]
mod revocation;
#[path = "wasi_tool/signed_conflict.rs"]
mod signed_conflict;
#[path = "wasi_tool/startup_probe.rs"]
mod startup_probe;

fn signed_fixture(plugin_id: &str, version: &str, capabilities: &[&str], reply: &str) -> Vec<u8> {
    signed_capability_fixture(plugin_id, version, "tool", capabilities, reply)
}

fn signed_capability_fixture(
    plugin_id: &str,
    version: &str,
    capability_type: &str,
    capabilities: &[&str],
    reply: &str,
) -> Vec<u8> {
    signed_capability_fixture_with_policy(
        plugin_id,
        version,
        capability_type,
        capabilities,
        reply,
        "fixed",
    )
}

fn signed_capability_fixture_with_policy(
    plugin_id: &str,
    version: &str,
    capability_type: &str,
    capabilities: &[&str],
    reply: &str,
    policy: &str,
) -> Vec<u8> {
    signed_capability_fixture_with_program(
        plugin_id,
        version,
        capability_type,
        capabilities,
        reply,
        policy,
        ("", &[]),
    )
}

fn signed_capability_fixture_with_program(
    plugin_id: &str,
    version: &str,
    capability_type: &str,
    capabilities: &[&str],
    reply: &str,
    policy: &str,
    (guest_prefix, conflicts): (&str, &[&str]),
) -> Vec<u8> {
    signed_configured_wasi_fixture(
        plugin_id,
        version,
        capability_type,
        capabilities,
        reply,
        policy,
        (guest_prefix, conflicts, ""),
    )
}
