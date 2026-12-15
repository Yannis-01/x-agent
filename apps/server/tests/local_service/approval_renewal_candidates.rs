//! 真实本机回环上验证原生续期候选权限与只读语义。

use super::*;
use core_bootstrap::device_credentials::TokenScope;
use core_bootstrap::mock_runtime::agent_loop::{
    ApprovalCapability, ApprovalRisk, CheckpointSealKey, KernelModelProvider, KernelModelRequest,
    KernelTextGateway, ModelAction, ModelReply, ModelUsage, TextOperation, TextProviderIdentity,
    TextToolCall, TextToolOutcome,
};
use core_contracts::{ApprovalId, CallContext, ErrorCategory};
use rusqlite::Connection;
use serde_json::{Value, json};

const PATH: &str = "/api/v1/approvals/renewal-candidates";
const SECRET_PAYLOAD: &str = "fixture-private-original-tool-text";

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn native_approval_candidates_identify_two_paused_turns_without_writes_or_payloads() {
    let data = tempfile::tempdir().unwrap();
    let service = LocalService::open(data.path(), loopback(), TOKEN)
        .await
        .unwrap()
        .with_checkpoint_key(CheckpointSealKey::new([0x75; 32]));
    let addr = service.local_addr().unwrap();
    let credentials = service.device_credentials().unwrap();
    for id in ["reviewer", "viewer"] {
        credentials
            .register_device(id, "local-user", "fixture")
            .unwrap();
    }
    credentials
        .register_device("other-user-reviewer", "other-user", "fixture")
        .unwrap();
    let ttl = Duration::from_secs(60);
    let reviewer = credentials
        .issue_token("reviewer", &[TokenScope::Approve], ttl)
        .unwrap();
    let ordinary = credentials
        .issue_token("viewer", &[TokenScope::Read, TokenScope::Write], ttl)
        .unwrap();
    let foreign = credentials
        .issue_token("other-user-reviewer", &[TokenScope::Approve], ttl)
        .unwrap();
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(service.serve_with_model(Model, Gateway, async {
        let _ = stopped.await;
    }));
    let launcher = bearer(TOKEN);
    let reviewer = bearer(reviewer.expose_secret());
    let ordinary = bearer(ordinary.expose_secret());
    let foreign = bearer(foreign.expose_secret());
    let db = Connection::open(data.path().join("db/codeagent.sqlite")).unwrap();
    let mut turns = Vec::new();
    for session in ["alpha", "beta"] {
        let added = request(
            addr,
            "POST",
            "/api/v1/sessions",
            &launcher,
            &json!({"session_id":session}).to_string(),
        )
        .await;
        assert!(added.starts_with("HTTP/1.1 201"), "{added}");
        let added = request(addr, "POST", &format!("/api/v1/sessions/{session}/turns"), &launcher, &json!({
            "request_id":format!("candidate-{session}"),"idempotency_key":format!("key-{session}"),"input":"审批夹具"
        }).to_string()).await;
        assert!(added.starts_with("HTTP/1.1 202"), "{added}");
        let turn = body(&added)["turn_id"].as_str().unwrap().to_owned();
        wait_turn(&db, &turn, "WaitingApproval").await;
        turns.push((session, turn));
    }

    let pending = get(addr, PATH, &reviewer).await;
    assert!(pending.starts_with("HTTP/1.1 200"), "{pending}");
    assert_eq!(body(&pending), json!({"candidates":[],"next_after":null}));
    for (_, turn) in &turns {
        db.execute(
            "UPDATE approval_requests SET expires_at='2000-01-01T00:00:00Z' WHERE turn_id=?1",
            [turn],
        )
        .unwrap();
        wait_turn(&db, turn, "Suspended").await;
    }
    for denied in [
        String::new(),
        ordinary,
        foreign,
        format!("{reviewer}Origin: http://{addr}\r\n"),
        format!("{launcher}Origin: http://{addr}\r\n"),
        format!("{reviewer}Sec-Fetch-Mode: same-origin\r\n"),
    ] {
        let rejected = get(addr, PATH, &denied).await;
        assert!(
            rejected.starts_with("HTTP/1.1 401") || rejected.starts_with("HTTP/1.1 403"),
            "{rejected}"
        );
        assert!(!rejected.contains("approval-turn-"));
    }
    let before = evidence(&db);
    let response = get(addr, PATH, &reviewer).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(
        response
            .to_ascii_lowercase()
            .contains("cache-control: no-store")
    );
    assert!(!response.contains(SECRET_PAYLOAD));
    let expected: Vec<_> = turns.iter().map(|(session, turn)| {
        let (approval, version): (String, i64) = db.query_row(
            "SELECT a.approval_id,t.state_version FROM approval_requests a JOIN turns t USING(turn_id) WHERE t.turn_id=?1",
            [turn], |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        json!({"approval_id":approval,"session_id":session,"turn_id":turn,"turn_state_version":version})
    }).collect();
    assert_eq!(
        body(&response),
        json!({"candidates":expected,"next_after":null})
    );
    assert_eq!(body(&get(addr, PATH, &launcher).await), body(&response));
    assert_eq!(evidence(&db), before);
    let first = &expected[0];
    let browser_renew = request(
        addr,
        "POST",
        &format!(
            "/api/v1/approvals/{}/renew",
            first["approval_id"].as_str().unwrap()
        ),
        &format!("{launcher}Origin: http://{addr}\r\n"),
        &json!({"request_id":"browser-r","idempotency_key":"browser-k",
                "turn_state_version":first["turn_state_version"]})
        .to_string(),
    )
    .await;
    assert!(browser_renew.starts_with("HTTP/1.1 403"), "{browser_renew}");
    let (_, second_turn) = &turns[1];
    let sealed: String = db
        .query_row(
            "SELECT checkpoint_json FROM checkpoints WHERE turn_id=?1",
            [second_turn],
            |row| row.get(0),
        )
        .unwrap();
    db.execute(
        "UPDATE checkpoints SET checkpoint_json = '{}' WHERE turn_id=?1",
        [second_turn],
    )
    .unwrap();
    let filtered = get(addr, PATH, &reviewer).await;
    assert_eq!(
        body(&filtered),
        json!({"candidates":[first],"next_after":null})
    );
    db.execute(
        "UPDATE checkpoints SET checkpoint_json=?1 WHERE turn_id=?2",
        [&sealed, second_turn],
    )
    .unwrap();
    assert_eq!(evidence(&db), before);
    let approval_id = first["approval_id"].as_str().unwrap();
    let renewed = request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{approval_id}/renew"),
        &reviewer,
        &json!({"request_id":"native-r","idempotency_key":"native-k",
                "turn_state_version":first["turn_state_version"]})
        .to_string(),
    )
    .await;
    assert!(renewed.starts_with("HTTP/1.1 202"), "{renewed}");
    let receipt = body(&renewed);
    assert_ne!(receipt["approval_id"], approval_id);
    assert_eq!(receipt["turn_id"], first["turn_id"]);
    assert_eq!(
        receipt["turn_state_version"],
        first["turn_state_version"].as_i64().unwrap() + 1
    );
    assert_eq!(
        body(&get(addr, PATH, &reviewer).await),
        json!({"candidates":[&expected[1]],"next_after":null}),
    );
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}

fn bearer(token: &str) -> String {
    format!("Authorization: Bearer {token}\r\nContent-Type: application/json\r\n")
}

fn body(response: &str) -> Value {
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}

async fn wait_turn(db: &Connection, turn: &str, expected: &str) {
    timeout(Duration::from_secs(5), async {
        loop {
            let state: String = db
                .query_row("SELECT state FROM turns WHERE turn_id=?1", [turn], |row| {
                    row.get(0)
                })
                .unwrap();
            if state == expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("expected approval lifecycle state");
}

fn evidence(db: &Connection) -> (i64, i64, i64) {
    db.query_row(
        "SELECT (SELECT count(*) FROM events), (SELECT count(*) FROM approval_renewal_receipts),
                (SELECT count(*) FROM audit_records WHERE action LIKE 'approval.%')",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .unwrap()
}

struct Model;

impl KernelModelProvider for Model {
    fn approval_provider_identity(&self) -> Option<TextProviderIdentity> {
        Some(TextProviderIdentity {
            plugin_id: "fixture.model".into(),
            plugin_version: "1".into(),
            config_digest: [0; 32],
        })
    }

    async fn complete(
        &self,
        _: KernelModelRequest<'_>,
        _: CallContext,
    ) -> Result<ModelReply, core_contracts::ModelFailure> {
        Ok(ModelReply {
            action: ModelAction::TextTool(TextToolCall {
                call_id: "fixture-tool".into(),
                operation: TextOperation::CountCharacters,
                text: SECRET_PAYLOAD.into(),
            }),
            usage: ModelUsage::default(),
        })
    }
}

struct Gateway;

impl KernelTextGateway for Gateway {
    fn approval_capability(&self, _: &TextToolCall, _: &CallContext) -> Option<ApprovalCapability> {
        Some(ApprovalCapability {
            plugin_id: "fixture.tool".into(),
            plugin_version: "1".into(),
            capability: "text".into(),
            action: "count".into(),
            parameter_digest: "a".repeat(64),
            permissions: ["text:count".into()].into_iter().collect(),
            risk: ApprovalRisk::High,
            policy_version: "fixture.v1".into(),
        })
    }

    async fn invoke(
        &self,
        _: &TextToolCall,
        approval: Option<&ApprovalId>,
        ctx: CallContext,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        assert!(
            approval.is_none(),
            "candidate lookup must not authorize any tool call"
        );
        let owner = ctx.session_id.as_ref().unwrap().as_str();
        let suffix = if owner == "alpha" { "a" } else { "b" };
        Ok(TextToolOutcome::ApprovalRequired(
            format!("approval-turn-{}", suffix.repeat(32)).into(),
        ))
    }
}
