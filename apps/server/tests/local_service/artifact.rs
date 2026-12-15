//! 真实 HTTP 审批后的产物写入和丢失确认时的恢复。

use super::*;
use axum::{Json, Router, routing::post};
use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

const CONTENT: &str = "由经过审批的模型提交的文本";
#[path = "artifact/disabled_restart.rs"]
mod disabled_restart;
#[path = "artifact/owner_review.rs"]
mod owner_review;
#[path = "artifact/read.rs"]
mod read;
#[path = "artifact/verify_export.rs"]
mod verify_export;
#[path = "artifact/websocket_review.rs"]
mod websocket_review;

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn production_artifact_commits_once_after_http_approval() {
    exercise(Fault::None).await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn production_artifact_reconciles_a_lost_result_without_replay() {
    exercise(Fault::Finish).await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn disabled_artifact_gateway_reconciles_only_verified_existing_effects() {
    exercise(Fault::DisabledRestart).await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn failed_artifact_settlement_does_not_block_the_unrelated_startup_queue() {
    exercise(Fault::Settlement).await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn deleting_an_approved_artifact_uses_verified_storage_and_reaps_after_restart() {
    exercise(Fault::DeleteAfter).await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn exporting_an_approved_artifact_preserves_verified_bytes_and_public_facts() {
    exercise(Fault::ExportAfter).await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn reading_a_managed_artifact_requires_session_access_and_verified_content() {
    exercise(Fault::ReadAfter).await;
}

#[derive(Clone, Copy)]
enum Fault {
    None,
    OwnerReview,
    WebSocketReview,
    Finish,
    Settlement,
    DisabledRestart,
    DeleteAfter,
    ExportAfter,
    ReadAfter,
}

async fn exercise(fault: Fault) {
    let inject_failure = matches!(
        fault,
        Fault::Finish | Fault::Settlement | Fault::DisabledRestart
    );
    let model_listener = tokio::net::TcpListener::bind(loopback()).await.unwrap();
    let model_address = model_listener.local_addr().unwrap();
    let model_calls = Arc::new(AtomicUsize::new(0));
    let count = model_calls.clone();
    let route = Router::new().route("/v1/chat/completions", post(move |Json(req): Json<Value>| {
        let count = count.clone();
        async move {
            let (finish_reason, message) = if count.fetch_add(1, Ordering::AcqRel) == 0 {
                assert!(req["tools"].as_array().unwrap().iter().any(|tool| tool["function"]["name"] == "save_artifact"));
                ("tool_calls", json!({
                    "role":"assistant", "content":null,
                    "tool_calls":[{"id":"saved", "type":"function", "function":{
                        "name":"save_artifact", "arguments":json!({"text":CONTENT}).to_string()
                    }}]
                }))
            } else {
                let last = req["messages"].as_array().unwrap().last().unwrap();
                assert!(last["role"] == "tool" || last["content"] == "hello");
                ("stop", json!({"role":"assistant","content":"已保存产物"}))
            };
            Json(json!({
                "choices":[{"index":0,"finish_reason":finish_reason,"message":message}],
                "usage":{"prompt_tokens":2,"completion_tokens":2,"total_tokens":4}
            }))
        }
    }));
    let model = tokio::spawn(async move { axum::serve(model_listener, route).await.unwrap() });
    let directory = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    let work = directory.path().canonicalize().unwrap();
    #[cfg(windows)]
    let work = directory.path();
    let data = work.join("private-data");
    codeagent_plugin_session_management::storage::create_private_managed_directory(&data).unwrap();
    let path = data.as_path();
    let profile = codeagent_plugin_configuration_and_feature_flags::Profile::from_yaml(
        "test",
        "runtime:\n  artifact_tool_enabled: true\n",
    )
    .unwrap();
    let key = core_bootstrap::mock_runtime::agent_loop::CheckpointSealKey::new([0x42; 32]);
    let service = LocalService::open_with_profile(path, loopback(), TOKEN, &profile)
        .await
        .unwrap()
        .with_checkpoint_key(key.clone());
    let gateway = service.artifact_gateway();
    let addr = service.local_addr().unwrap();
    let approval_auth = if !inject_failure {
        use core_bootstrap::device_credentials::TokenScope;
        let devices = service.device_credentials().unwrap();
        devices
            .register_device("review", "local-user", "fixture-review")
            .unwrap();
        devices
            .register_device("ordinary", "local-user", "fixture-ordinary")
            .unwrap();
        let ttl = std::time::Duration::from_secs(60);
        assert!(
            devices
                .issue_token("review", &[TokenScope::Approve, TokenScope::Write], ttl)
                .is_err()
        );
        let approval = devices
            .issue_token("review", &[TokenScope::Approve], ttl)
            .unwrap();
        let ordinary = devices
            .issue_token("ordinary", &[TokenScope::Read, TokenScope::Write], ttl)
            .unwrap();
        let proof = devices.browser_csrf_proof(ordinary.expose_secret());
        Some((approval, ordinary, proof))
    } else {
        None
    };
    let foreign = if matches!(fault, Fault::ReadAfter) {
        let devices = service.device_credentials().unwrap();
        devices
            .register_device("foreign-reader", "another-user", "fixture-foreign")
            .unwrap();
        Some(
            devices
                .issue_token(
                    "foreign-reader",
                    &[core_bootstrap::device_credentials::TokenScope::Read],
                    std::time::Duration::from_secs(60),
                )
                .unwrap(),
        )
    } else {
        None
    };
    let provider =
        codeagent_plugin_model_providers::LoopbackModelProvider::new(model_address, "model", None)
            .unwrap()
            .with_artifact_tool();
    let (stop, stopped) = oneshot::channel();
    let run = tokio::spawn(service.serve_with_model(provider, gateway, async {
        let _ = stopped.await;
    }));
    let auth = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
    assert!(
        request(
            addr,
            "POST",
            "/api/v1/sessions",
            &auth,
            r#"{"session_id":"artifact"}"#
        )
        .await
        .starts_with("HTTP/1.1 201")
    );
    let response = request(
        addr,
        "POST",
        "/api/v1/sessions/artifact/turns",
        &auth,
        r#"{"request_id":"r","idempotency_key":"k","input":"保存产物","client_capabilities":[]}"#,
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    let turn = response_body(&response)["turn_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let db_path = path.join("db").join("codeagent.sqlite");
    let db = Connection::open(&db_path).unwrap();
    wait_state(&db, &turn, "WaitingApproval").await;
    if matches!(fault, Fault::ReadAfter) {
        read::assert_feature_and_empty_catalog(addr, &auth).await;
    }
    assert_eq!(
        std::fs::read_dir(path.join("artifacts")).unwrap().count(),
        0
    );
    let (approval, version): (String, i64) = db.query_row(
        "SELECT a.approval_id, t.state_version FROM approval_requests a JOIN turns t USING(turn_id)
         WHERE t.turn_id = ?1",
        [&turn], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    if inject_failure {
        db.execute_batch(
            "CREATE TRIGGER fail_artifact_finish BEFORE INSERT ON events
                WHEN NEW.event_type = 'InvocationCompleted' BEGIN SELECT RAISE(ABORT, 'test'); END;",
        ).unwrap();
    }
    let approval_path = format!("/api/v1/approvals/{approval}/respond");
    let command = json!({
        "request_id":"approval-r", "idempotency_key":"approval-k", "approval_id":approval,
        "turn_state_version":version,"decision":"approved"
    })
    .to_string();
    let mut decision_auth = auth.clone();
    let mut websocket_receipt = None;
    if let Some((operator, ordinary, proof)) = &approval_auth {
        decision_auth = format!(
            "Authorization: Bearer {}\r\nContent-Type: application/json\r\n",
            operator.expose_secret()
        );
        let ordinary_auth = format!(
            "Authorization: Bearer {}\r\nContent-Type: application/json\r\nOrigin: http://{addr}\r\n",
            ordinary.expose_secret(),
        );
        assert!(
            request(addr, "POST", &approval_path, &ordinary_auth, &command)
                .await
                .starts_with("HTTP/1.1 403")
        );
        let origin = format!("{decision_auth}Origin: http://{addr}\r\n");
        assert!(
            request(addr, "POST", &approval_path, &origin, &command)
                .await
                .starts_with("HTTP/1.1 401")
        );
        assert!(
            request(addr, "GET", "/api/v1/capabilities", &decision_auth, "")
                .await
                .starts_with("HTTP/1.1 401")
        );
        let authorize = format!("/api/v1/approvals/{approval}/authorize");
        assert!(
            request(addr, "POST", &authorize, &decision_auth, &command)
                .await
                .starts_with("HTTP/1.1 401")
        );
        if matches!(fault, Fault::OwnerReview) {
            owner_review::reject_foreign_scope(
                &db,
                addr,
                &ordinary_auth,
                proof,
                &approval,
                &command,
            )
            .await;
            decision_auth = owner_review::review(
                addr,
                &ordinary_auth,
                proof,
                &approval,
                &turn,
                version,
                &command,
            )
            .await;
        }
        if matches!(fault, Fault::WebSocketReview) {
            websocket_receipt = Some(
                websocket_review::approve(addr, ordinary.expose_secret(), proof, &command).await,
            );
            decision_auth = format!("{ordinary_auth}X-CodeAgent-CSRF: {proof}\r\n");
        }
    }
    if websocket_receipt.is_none() {
        let response = request(addr, "POST", &approval_path, &decision_auth, &command).await;
        assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    }
    wait_state(
        &db,
        &turn,
        if inject_failure {
            "Reconcile"
        } else {
            "Completed"
        },
    )
    .await;
    let repeat = request(addr, "POST", &approval_path, &decision_auth, &command).await;
    assert!(repeat.starts_with("HTTP/1.1 202"), "{repeat}");
    if let Some(receipt) = websocket_receipt {
        assert_eq!(receipt, response_body(&repeat));
    }
    if matches!(fault, Fault::OwnerReview | Fault::WebSocketReview) {
        owner_review::verify_completed(&db, addr, &decision_auth, &approval).await;
    }
    if matches!(fault, Fault::DeleteAfter) {
        confirm_artifact_deletion(&db, path, addr, &auth).await;
    }
    if matches!(fault, Fault::ExportAfter) {
        verify_export::assert_approved_artifact(&db, path, addr, &auth).await;
    }
    if let Some(foreign) = foreign {
        let foreign_auth = format!("Authorization: Bearer {}\r\n", foreign.expose_secret());
        read::assert_read_boundaries(&db, path, addr, &auth, &foreign_auth).await;
    }
    stop.send(()).unwrap();
    run.await.unwrap().unwrap();
    assert_file(path);
    if matches!(fault, Fault::DeleteAfter) {
        resume_artifact_cleanup(&db, path).await;
        model.abort();
        return;
    }
    if inject_failure {
        assert_eq!(model_calls.load(Ordering::Acquire), 1);
        db.execute_batch("DROP TRIGGER fail_artifact_finish")
            .unwrap();
        if matches!(fault, Fault::Settlement) {
            verify_failed_settlement(&db, path, &turn, &profile, model_address).await;
        }
        if matches!(fault, Fault::DisabledRestart) {
            disabled_restart::assert_reconciliation_while_disabled(&db, path, &turn, &approval)
                .await;
        } else {
            let service = LocalService::open_with_profile(path, loopback(), TOKEN, &profile)
                .await
                .unwrap()
                .with_checkpoint_key(key);
            wait_state(&db, &turn, "Failed").await;
            service.serve_until(async {}).await.unwrap();
        }
    } else {
        assert_eq!(model_calls.load(Ordering::Acquire), 2);
    }
    assert_file(path);
    let (phase, side_effect, count): (String, String, u32) = db.query_row(
        "SELECT phase, side_effect_state, count(*) FROM invocations WHERE turn_id = ?1 AND kind = 'Tool'",
        [&turn], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).unwrap();
    assert_eq!(
        (phase.as_str(), side_effect.as_str(), count),
        ("Completed", "Completed", 1)
    );
    model.abort();
}

async fn confirm_artifact_deletion(db: &Connection, path: &Path, addr: SocketAddr, auth: &str) {
    let (version, id): (i64, String) = db
        .query_row(
            "SELECT s.state_version, i.invocation_id FROM sessions s JOIN turns t USING(session_id)
         JOIN invocations i USING(turn_id)
         WHERE s.session_id='artifact' AND i.plugin_id='codeagent.tool.artifact'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let uri = "/api/v1/sessions/artifact/delete";
    let original = path.join("artifacts").join(format!("{id}.txt"));
    let command =
        json!({"request_id":"delete-r","idempotency_key":"delete-k","state_version":version});
    let preview = request(addr, "POST", uri, auth, &command.to_string()).await;
    assert!(preview.starts_with("HTTP/1.1 202"), "{preview}");
    let mut confirmation = command;
    confirmation["confirmation_token"] = response_body(&preview)["confirmation_token"].clone();
    std::fs::write(&original, b"unverified fixture contents").unwrap();
    let rejected = request(addr, "POST", uri, auth, &confirmation.to_string()).await;
    assert!(rejected.starts_with("HTTP/1.1 409"), "{rejected}");
    std::fs::write(&original, CONTENT).unwrap();
    let accepted = request(addr, "POST", uri, auth, &confirmation.to_string()).await;
    assert!(accepted.starts_with("HTTP/1.1 202"), "{accepted}");
    assert_eq!(response_body(&accepted)["state"], "Deleted");
    let queued: String = db
        .query_row(
            "SELECT state FROM session_artifact_gc_jobs WHERE artifact_id=?1",
            [&id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(queued, "Pending");
    assert!(original.is_file());
}

async fn resume_artifact_cleanup(db: &Connection, path: &Path) {
    let id: String = db
        .query_row(
            "SELECT artifact_id FROM session_artifact_gc_jobs",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let directory = path.join("artifacts");
    let original = directory.join(format!("{id}.txt"));
    let isolated = directory.join(format!(".gc-{id}.txt"));
    std::fs::rename(original, &isolated).unwrap();
    // 模拟已隔离文件、尚未提交完成状态时进程退出。
    db.execute(
        "UPDATE session_artifact_gc_jobs SET state='Claimed', attempts=1,
            eligible_at='2000-01-01T00:00:00Z' WHERE artifact_id=?1",
        [&id],
    )
    .unwrap();
    let service = LocalService::open(path, loopback(), TOKEN).await.unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let removed = timeout(Duration::from_secs(4), async {
        loop {
            let audits: u32 = db.query_row(
                "SELECT COUNT(*) FROM audit_records WHERE action='session.artifact_gc' AND decision='removed'",
                [], |row| row.get(0),
            ).unwrap();
            if audits == 1 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await;
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
    assert!(removed.is_ok());
    assert!(!isolated.exists());
}

async fn verify_failed_settlement(
    db: &Connection,
    path: &Path,
    turn: &str,
    profile: &codeagent_plugin_configuration_and_feature_flags::Profile,
    model: SocketAddr,
) {
    let queued = queued_turn_store(path);
    assert_eq!(
        queued.load_turn("queued-turn-1").unwrap().unwrap().state,
        "Admitted"
    );
    db.execute(
        "UPDATE workspaces SET owner_id = 'local-user', root_path = './queued' WHERE workspace_id = 'w'",
        [],
    )
    .unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_artifact_reconcile BEFORE INSERT ON events
            WHEN NEW.event_type = 'InvocationReconciled' BEGIN SELECT RAISE(ABORT, 'test'); END;",
    )
    .unwrap();
    let service = LocalService::open_with_profile(path, loopback(), TOKEN, profile)
        .await
        .unwrap();
    assert_eq!(
        core_bootstrap::StatusFile::new(path)
            .read()
            .unwrap()
            .unwrap()
            .reason_code,
        core_bootstrap::ReasonCode::Ready
    );
    wait_state(db, turn, "Reconcile").await;
    let (stop, stopped) = oneshot::channel();
    let provider =
        codeagent_plugin_model_providers::LoopbackModelProvider::new(model, "model", None).unwrap();
    let run = tokio::spawn(service.serve_with_model(provider, super::NoTools, async {
        let _ = stopped.await;
    }));
    wait_state(db, "queued-turn-1", "Completed").await;
    stop.send(()).unwrap();
    run.await.unwrap().unwrap();
    db.execute_batch("DROP TRIGGER fail_artifact_reconcile")
        .unwrap();
}

fn assert_file(path: &Path) {
    let files: Vec<_> = std::fs::read_dir(path.join("artifacts"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(files.len(), 1);
    assert_eq!(std::fs::read_to_string(&files[0]).unwrap(), CONTENT);
}

fn response_body(response: &str) -> Value {
    serde_json::from_str(response.split_once("\r\n\r\n").expect("HTTP headers").1)
        .expect("JSON response")
}

async fn wait_state(db: &Connection, turn: &str, expected: &str) {
    timeout(Duration::from_secs(8), async {
        loop {
            let state: String = db
                .query_row(
                    "SELECT state FROM turns WHERE turn_id = ?1",
                    [turn],
                    |row| row.get(0),
                )
                .unwrap();
            if state == expected {
                return;
            }
            assert!(
                state != "Failed" && state != "Cancelled",
                "waited for {expected}, got {state}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("Turn {turn} did not reach {expected}"));
}
