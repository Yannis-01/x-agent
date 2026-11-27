//! 真实 HTTP 路由返回自动授权决定之前，必须有已提交的脱敏审计。

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use codeagent_plugin_session_management::storage::SqliteStore;
use core_bootstrap::{ServerState, router};
use rusqlite::Connection;
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "policy-test-launcher";
const RAW_PARAMETER: &str = "private-parameter-never-persist";
const RAW_PERMISSION: &str = "private-permission-never-persist";
const RAW_CAPABILITY: &str = "private-capability-never-persist";

fn setup() -> (tempfile::TempDir, Connection, ServerState) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("policy.sqlite");
    let mut state = ServerState::with_storage(SqliteStore::open(&path).unwrap());
    state.auth_token = Some(TOKEN.into());
    state
        .capability_gateway
        .lock()
        .unwrap()
        .register_permissions("fixture.policy", [RAW_PERMISSION.to_owned()]);
    (directory, Connection::open(path).unwrap(), state)
}

fn capability() -> Value {
    json!({
        "request_id":"request-policy", "subject_id":"local-user", "session_id":"session-policy",
        "turn_id":"turn-policy", "plugin_id":"fixture.policy", "plugin_version":"1.0.0",
        "capability":RAW_CAPABILITY,"action":"read","parameter_digest":RAW_PARAMETER,
        "permissions":[RAW_PERMISSION],"risk":"medium","policy_version":"policy-v1"
    })
}

async fn evaluate(app: &Router, command: &Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/capabilities/evaluate")
        .header("authorization", format!("Bearer {TOKEN}"))
        .header("content-type", "application/json")
        .body(Body::from(command.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn automatic_decisions_commit_once_and_recheck_current_policy() {
    let (_directory, observer, state) = setup();
    let app = router(state.clone());
    let input = capability();
    for _ in 0..2 {
        let (status, body) = evaluate(&app, &input).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["decision"], "allow");
    }
    // 旧请求标识和绑定没有授权缓存，权限被撤销后仍必须重新决策。
    state
        .capability_gateway
        .lock()
        .unwrap()
        .register_permissions("fixture.policy", []);
    for _ in 0..2 {
        let (status, body) = evaluate(&app, &input).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["decision"], "deny");
    }
    let mut rows = observer
        .prepare(
            "SELECT request_id, subject_id, session_id, turn_id, plugin_id, plugin_version,
                decision, resource, details_digest FROM audit_records
         WHERE action='policy.evaluate' ORDER BY decision",
        )
        .unwrap();
    let audits: Vec<Vec<String>> = rows
        .query_map([], |row| (0..9).map(|i| row.get(i)).collect())
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(audits.len(), 2);
    assert_eq!(audits[0][6], "allow");
    assert_eq!(audits[1][6], "deny");
    for audit in &audits {
        assert_eq!(
            audit[..6],
            [
                "request-policy",
                "local-user",
                "session-policy",
                "turn-policy",
                "fixture.policy",
                "1.0.0"
            ]
        );
        assert_eq!(audit[7].len(), 64);
        assert_eq!(audit[8].len(), 64);
        for value in [RAW_PARAMETER, RAW_PERMISSION, RAW_CAPABILITY] {
            assert!(audit.iter().all(|field| !field.contains(value)));
        }
    }
    let mut alternate = input;
    alternate["parameter_digest"] = json!("different private operation");
    assert_eq!(evaluate(&app, &alternate).await.1["decision"], "deny");
    assert_eq!(
        observer
            .query_row(
                "SELECT count(*) FROM audit_records WHERE action='policy.evaluate'",
                [],
                |row| row.get::<_, u32>(0)
            )
            .unwrap(),
        3
    );
}

#[tokio::test]
async fn an_uncommitted_audit_never_returns_an_automatic_decision() {
    let (_directory, observer, state) = setup();
    observer.execute_batch(
        "CREATE TRIGGER reject_policy_audit BEFORE INSERT ON audit_records
         WHEN NEW.action='policy.evaluate' BEGIN SELECT RAISE(ABORT,'policy audit unavailable'); END;"
    ).unwrap();
    let app = router(state);
    let mut input = capability();
    for permissions in [json!([RAW_PERMISSION]), json!(["denied"])] {
        input["permissions"] = permissions;
        let (status, body) = evaluate(&app, &input).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(body.get("decision").is_none());
        assert_eq!(body["retryable"], false);
    }
}
