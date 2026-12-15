//! 真实隔离 Worker 只接收批准摘要，宿主写入后按已落盘证据恢复。

use super::http::http;
use super::*;
use axum::{Json, Router, routing::post};
use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use codeagent_plugin_model_providers::LoopbackModelProvider;
use core_bootstrap::mock_runtime::agent_loop::CheckpointSealKey;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    sync::{Arc, atomic::AtomicUsize},
};
use tokio::{net::TcpListener, sync::oneshot, time::timeout};

const ARTIFACT: &str = "经过审批的原始正文只由宿主写入";

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn approved_signed_worker_executor_reconciles_lost_commit_without_repeating_effect() {
    exercise(Fault::LostCommit).await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn invalid_signed_worker_proof_keeps_the_host_file_unpublished() {
    exercise(Fault::IncorrectProof).await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn revoked_worker_artifact_uses_verified_history_without_relaunching_the_worker() {
    exercise(Fault::RevokedAfterCommit).await;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    LostCommit,
    IncorrectProof,
    RevokedAfterCommit,
}

async fn exercise(fault: Fault) {
    let fixture = tempfile::tempdir().unwrap();
    let data = fixture.path().join("private-data");
    codeagent_plugin_session_management::storage::create_private_managed_directory(&data).unwrap();
    let version = if fault == Fault::IncorrectProof {
        "2.0.0"
    } else {
        "1.0.0"
    };
    let (zip, trust) = signed_fixture_version(
        fixture.path(),
        version,
        false,
        "executor.save_note",
        false,
        false,
    );
    let package = fixture.path().join("executor.zip");
    std::fs::write(&package, &zip).unwrap();
    install_local_plugin(&data, &package, &trust).unwrap();
    let digest = hex::encode(Sha256::digest(&zip));
    let selection = format!("fixture.worker@{version}#{digest}");
    let profile =
        Profile::from_yaml("fixture", "runtime:\n  artifact_tool_enabled: true\n").unwrap();

    let model_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model_address = model_listener.local_addr().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let callback_count = Arc::clone(&calls);
    let model_route = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(request): Json<Value>| {
            let callback_count = Arc::clone(&callback_count);
            async move {
                assert_eq!(callback_count.fetch_add(1, Ordering::AcqRel), 0);
                assert!(request["tools"].as_array().unwrap().iter()
                    .any(|tool| tool["function"]["name"] == "save_artifact"));
                Json(json!({
                    "choices":[{"index":0,"finish_reason":"tool_calls","message":{
                        "role":"assistant","content":null,"tool_calls":[{
                            "id":"save","type":"function","function":{
                                "name":"save_artifact","arguments":json!({"text":ARTIFACT}).to_string()
                            }
                        }]
                    }}],
                    "usage":{"prompt_tokens":2,"completion_tokens":2,"total_tokens":4}
                }))
            }
        }),
    );
    let model =
        tokio::spawn(async move { axum::serve(model_listener, model_route).await.unwrap() });

    let service = open_executor(&data, &profile, trust.clone(), &selection).await;
    let gateway = service.artifact_gateway();
    let fingerprint = service
        .worker_executor_fingerprint()
        .expect("配置已固定签名 Executor");
    let provider = LoopbackModelProvider::new(model_address, "fixture", None)
        .unwrap()
        .with_artifact_tool();
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let runner = tokio::spawn(service.serve_with_loopback_model(
        provider,
        gateway,
        Some(fingerprint),
        async {
            let _ = stopped.await;
        },
    ));

    let session = http(
        address,
        "POST",
        "/api/v1/sessions",
        r#"{"session_id":"worker-executor"}"#,
    )
    .await;
    assert!(session.starts_with("HTTP/1.1 201"), "{session}");
    let admission = http(address, "POST", "/api/v1/sessions/worker-executor/turns",
        r#"{"request_id":"submit-r","idempotency_key":"submit-k","input":"保存这条笔记","client_capabilities":[]}"#).await;
    assert!(admission.starts_with("HTTP/1.1 202"), "{admission}");

    let db = Connection::open(data.join("db/codeagent.sqlite")).unwrap();
    wait_for_state(&db, "WaitingApproval").await;
    let (approval, turn_version): (String, i64) = db
        .query_row(
            "SELECT approval_id, state_version FROM approval_requests JOIN turns USING(turn_id)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let file = data
        .join("artifacts")
        .join(format!("{:x}.txt", Sha256::digest(approval.as_bytes())));
    assert!(!file.exists());
    if fault != Fault::IncorrectProof {
        db.execute_batch(
            "CREATE TRIGGER fail_worker_effect_commit BEFORE INSERT ON events
             WHEN NEW.event_type = 'InvocationCompleted' BEGIN SELECT RAISE(ABORT, 'test'); END;",
        )
        .unwrap();
    }
    let approve = format!("/api/v1/approvals/{approval}/respond");
    let body = json!({"request_id":"accept-r","idempotency_key":"accept-k","approval_id": approval,
        "turn_state_version":turn_version,"decision":"approved"})
    .to_string();
    for _ in 0..2 {
        let response = http(address, "POST", &approve, &body).await;
        assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    }
    if fault == Fault::IncorrectProof {
        wait_for_state(&db, "Failed").await;
        assert!(!file.exists());
        assert_eq!(
            ledger(&db, version),
            ("Failed".into(), "NotPublished".into(), digest.clone())
        );
        delete_unpublished_session(address, &db).await;
    } else {
        wait_for_state(&db, "Reconcile").await;
        assert_eq!(std::fs::read(&file).unwrap(), ARTIFACT.as_bytes());
        assert_eq!(
            ledger(&db, version),
            ("Started".into(), "OutcomeUnknown".into(), digest.clone())
        );
        if fault == Fault::RevokedAfterCommit {
            let response = http(
                address, "POST", "/api/v1/plugins/fixture.worker/emergency-revoke",
                &json!({"version":version,"package_sha256":digest,"reason":"fixture","confirm":true}).to_string(),
            ).await;
            assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        }
    }
    stop.send(()).unwrap();
    timeout(Duration::from_secs(8), runner)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    if fault == Fault::IncorrectProof {
        assert_eq!(calls.load(Ordering::Acquire), 1);
        model.abort();
        return;
    }

    db.execute_batch("DROP TRIGGER fail_worker_effect_commit")
        .unwrap();
    let service = if fault == Fault::RevokedAfterCommit {
        let inventory = codeagent_plugin_extension_management::PluginInstallationStore::open(
            data.join("plugins"),
            codeagent_plugin_extension_management::HostCompatibility::default(),
        )
        .unwrap();
        let record = inventory.list_revocations().unwrap().pop().unwrap();
        assert_eq!(
            record.mode,
            codeagent_plugin_extension_management::PluginRevocationMode::Emergency
        );
        assert!(
            inventory
                .load_verified("fixture.worker", version, &trust)
                .is_err()
        );
        let signed_archive = data.join(record.storage_reference);
        let (approval_id, checkpoint_id): (String, String) = db
            .query_row(
                "SELECT l.approval_id,l.checkpoint_id FROM checkpoint_approval_links l
             JOIN turns t USING(checkpoint_id) WHERE t.session_id='worker-executor'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        let open_without_worker = || {
            LocalService::open_with_installed_plugins(
                &data,
                "127.0.0.1:0".parse().unwrap(),
                "fixture-token",
                &profile,
                trust.clone(),
            )
        };
        // 每份否定证据分别验证，任何一项错误都应保留原调用和执行槽。
        std::fs::write(&file, b"wrong artifact bytes").unwrap();
        let service = open_without_worker().await.unwrap();
        assert_eq!(ledger(&db, version).1, "OutcomeUnknown");
        service.serve_until(async {}).await.unwrap();
        std::fs::write(&file, ARTIFACT.as_bytes()).unwrap();
        std::fs::write(&signed_archive, b"not the signed package").unwrap();
        let service = open_without_worker().await.unwrap();
        assert_eq!(ledger(&db, version).1, "OutcomeUnknown");
        service.serve_until(async {}).await.unwrap();
        std::fs::write(&signed_archive, &zip).unwrap();
        db.execute(
            "DELETE FROM checkpoint_approval_links WHERE approval_id=?1",
            [&approval_id],
        )
        .unwrap();
        let service = open_without_worker().await.unwrap();
        assert_eq!(ledger(&db, version).1, "OutcomeUnknown");
        service.serve_until(async {}).await.unwrap();
        db.execute(
            "INSERT INTO checkpoint_approval_links(checkpoint_id,approval_id) VALUES (?1,?2)",
            [&checkpoint_id, &approval_id],
        )
        .unwrap();
        let service = open_without_worker().await.unwrap();
        assert!(service.worker_executor_fingerprint().is_none());
        assert_eq!(
            std::fs::read_dir(data.join("worker-runtime"))
                .unwrap()
                .count(),
            0
        );
        service
    } else {
        open_executor(&data, &profile, trust, &selection).await
    };
    wait_for_state(&db, "Failed").await;
    assert_eq!(
        ledger(&db, version),
        ("Completed".into(), "Completed".into(), digest)
    );
    let confirmed: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM events WHERE event_type='InvocationReconciled'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(confirmed, 1);
    assert_eq!(std::fs::read(file).unwrap(), ARTIFACT.as_bytes());
    assert_eq!(calls.load(Ordering::Acquire), 1);
    service.serve_until(async {}).await.unwrap();
    model.abort();
}

async fn open_executor(
    data: &Path,
    profile: &Profile,
    trust: TrustedKeyRing,
    selection: &str,
) -> LocalService {
    let binding = WorkerBinding::parse_executor(selection).unwrap();
    LocalService::open_with_runtime(
        data,
        "127.0.0.1:0".parse().unwrap(),
        "fixture-token",
        profile,
        trust,
        async |service| service.attach_installed_worker(binding, profile).await,
        |_| Ok(()),
    )
    .await
    .unwrap()
    .with_checkpoint_key(CheckpointSealKey::new([0x44; 32]))
}

async fn wait_for_state(db: &Connection, expected: &str) {
    timeout(Duration::from_secs(8), async {
        loop {
            let state = db
                .query_row(
                    "SELECT state FROM turns WHERE session_id='worker-executor'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .unwrap();
            if state == expected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("Turn 未达到 {expected}"));
}

fn ledger(db: &Connection, version: &str) -> (String, String, String) {
    let records = db
        .prepare(
            "SELECT phase, side_effect_state, package_digest
        FROM invocations JOIN external_invocation_targets USING(invocation_id)
        WHERE kind='Executor' AND plugin_id='fixture.worker' AND plugin_version=?1
          AND capability='executor.save_note' AND action='save_note'",
        )
        .unwrap()
        .query_map([version], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<Vec<(String, String, String)>, _>>()
        .unwrap();
    let [record] = records.as_slice() else {
        panic!("预期一个 Executor 账本，得到 {records:?}")
    };
    record.clone()
}

async fn delete_unpublished_session(address: SocketAddr, db: &Connection) {
    let version: i64 = db
        .query_row(
            "SELECT state_version FROM sessions WHERE session_id='worker-executor'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let uri = "/api/v1/sessions/worker-executor/delete";
    let mut command =
        json!({"request_id":"delete-r","idempotency_key":"delete-k","state_version":version});
    let preview = http(address, "POST", uri, &command.to_string()).await;
    assert!(preview.starts_with("HTTP/1.1 202"), "{preview}");
    let preview: Value = serde_json::from_str(preview.split_once("\r\n\r\n").unwrap().1).unwrap();
    command["confirmation_token"] = preview["confirmation_token"].clone();
    let removal = http(address, "POST", uri, &command.to_string()).await;
    assert!(removal.starts_with("HTTP/1.1 202"), "{removal}");
    assert!(removal.contains("Deleted"));
    let jobs: i64 = db
        .query_row("SELECT COUNT(*) FROM session_artifact_gc_jobs", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(jobs, 0);
}
