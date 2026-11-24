//! 紧急撤销进度由受控枚举解释，命令行保留固定的脱敏错误。

use super::*;

const SECRET_REASON: &str = "private-operator-reason";
const SECRET_DETAIL: &str = "private-service-detail";
const VISIBLE: &str = "撤销记录已可见，派发已阻断，持久同步尚待确认。请重发原请求复验。";
const RECORDED: &str = "撤销记录已持久化，运行时收束或主库投影尚待确认。请重发原请求复验。";
const UNKNOWN: &str = "紧急撤销结果未获确认。";

#[tokio::test]
async fn cli_shows_only_verified_revocation_progress_and_never_echoes_untrusted_errors() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    let routes = Router::new().route(
        ROUTE,
        post(move |Path(id): Path<String>, Json(body): Json<Value>| {
            let seen = Arc::clone(&seen);
            async move {
                assert_eq!(body["reason"], SECRET_REASON);
                seen.lock().unwrap().push(id.clone());
                let (status, code, retryable, state) = match id.as_str() {
                    "visible" => (503, "unavailable", true, json!("visible_sync_unconfirmed")),
                    "recorded" => (
                        503,
                        "unavailable",
                        true,
                        json!("recorded_pending_confirmation"),
                    ),
                    "wrong-status" => (
                        409,
                        "unavailable",
                        true,
                        json!("recorded_pending_confirmation"),
                    ),
                    "wrong-code" => (
                        503,
                        "private-code",
                        true,
                        json!("recorded_pending_confirmation"),
                    ),
                    "not-retryable" => (
                        503,
                        "unavailable",
                        false,
                        json!("recorded_pending_confirmation"),
                    ),
                    "unknown-state" => (503, "unavailable", true, json!("private-state-value")),
                    "wrong-type" => (
                        503,
                        "unavailable",
                        true,
                        json!({"state":"recorded_pending_confirmation"}),
                    ),
                    "missing-state" => (503, "unavailable", true, Value::Null),
                    _ => panic!("收到意外的测试请求 {id}"),
                };
                let details = match state {
                    Value::Null => json!({}),
                    state => json!({"revocation_state":state,"reason":SECRET_REASON}),
                };
                (
                    StatusCode::from_u16(status).unwrap(),
                    Json(json!({
                        "status":503, "code":code, "detail":SECRET_DETAIL,
                        "retryable":retryable, "details":details,
                    })),
                )
            }
        }),
    );
    let (address, task) = listen(routes).await;
    let digest = "a".repeat(64);
    let cases = [
        ("visible", VISIBLE),
        ("recorded", RECORDED),
        ("wrong-status", UNKNOWN),
        ("wrong-code", UNKNOWN),
        ("not-retryable", UNKNOWN),
        ("unknown-state", UNKNOWN),
        ("wrong-type", UNKNOWN),
        ("missing-state", UNKNOWN),
    ];
    for (id, message) in cases {
        let output = run_cli(
            address,
            Some(TOKEN),
            &[
                "plugin",
                "emergency-revoke",
                id,
                "1.2.3",
                &digest,
                "--reason",
                SECRET_REASON,
                "--confirm",
            ],
        )
        .await;
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert_eq!(
            String::from_utf8(output.stderr).unwrap().trim_end(),
            message,
            "{id}"
        );
    }
    assert_eq!(requests.lock().unwrap().as_slice(), cases.map(|(id, _)| id));
    task.abort();
}
