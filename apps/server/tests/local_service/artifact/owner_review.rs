//! 会话所有者通过正常浏览器权限查看、确认及重放运行时审批。

use super::*;

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn session_owner_with_csrf_can_only_decide_a_bound_runtime_approval() {
    exercise(Fault::OwnerReview).await;
}

pub(super) async fn reject_foreign_scope(
    db: &Connection,
    address: SocketAddr,
    browser_auth: &str,
    csrf: &str,
    approval: &str,
    command: &str,
) {
    // 构造已存在且仍在同一等待版本的异主体审批，确保拒绝来自所有权而非缺失或版本冲突。
    db.execute_batch(
        "BEGIN;
         UPDATE workspaces SET owner_id='outside-owner' WHERE workspace_id='workspace-local';
         UPDATE approval_requests SET subject_id='outside-owner' WHERE session_id='artifact';
         COMMIT;",
    )
    .unwrap();
    let read = request(
        address,
        "GET",
        "/api/v1/sessions/artifact/approval",
        browser_auth,
        "",
    )
    .await;
    let csrf_auth = format!("{browser_auth}X-CodeAgent-CSRF: {csrf}\r\n");
    let path = format!("/api/v1/approvals/{approval}/respond");
    let write = request(address, "POST", &path, &csrf_auth, command).await;
    db.execute_batch(
        "BEGIN;
         UPDATE workspaces SET owner_id='local-user' WHERE workspace_id='workspace-local';
         UPDATE approval_requests SET subject_id='local-user' WHERE session_id='artifact';
         COMMIT;",
    )
    .unwrap();
    assert!(read.starts_with("HTTP/1.1 404"), "{read}");
    assert!(write.starts_with("HTTP/1.1 404"), "{write}");
}

pub(super) async fn review(
    address: SocketAddr,
    browser_auth: &str,
    csrf: &str,
    approval: &str,
    turn: &str,
    version: i64,
    command: &str,
) -> String {
    let preview = request(
        address,
        "GET",
        "/api/v1/sessions/artifact/approval",
        browser_auth,
        "",
    )
    .await;
    assert!(preview.starts_with("HTTP/1.1 200"), "{preview}");
    let view = response_body(&preview);
    assert_eq!(view["approval_id"], approval);
    assert_eq!(view["session_id"], "artifact");
    assert_eq!(view["turn_id"], turn);
    assert_eq!(view["turn_state_version"], version);
    assert_eq!(view["risk"], "high");
    assert!(!preview.contains(CONTENT));
    let csrf_auth = format!("{browser_auth}X-CodeAgent-CSRF: {csrf}\r\n");
    let mut stale: Value = serde_json::from_str(command).unwrap();
    stale["turn_state_version"] = json!(version + 1);
    let path = format!("/api/v1/approvals/{approval}/respond");
    assert!(
        request(address, "POST", &path, &csrf_auth, &stale.to_string())
            .await
            .starts_with("HTTP/1.1 409")
    );
    assert!(
        request(
            address,
            "POST",
            &format!("/api/v1/approvals/{approval}/authorize"),
            &csrf_auth,
            command
        )
        .await
        .starts_with("HTTP/1.1 403")
    );
    assert!(
        request(
            address,
            "POST",
            &format!("/api/v1/approvals/{approval}/renew"),
            &csrf_auth,
            command
        )
        .await
        .starts_with("HTTP/1.1 403")
    );
    assert!(
        request(
            address,
            "POST",
            "/api/v1/capabilities/evaluate",
            &csrf_auth,
            command
        )
        .await
        .starts_with("HTTP/1.1 403")
    );
    assert!(
        request(
            address,
            "GET",
            "/api/v1/sessions/not-owned/approval",
            browser_auth,
            ""
        )
        .await
        .starts_with("HTTP/1.1 404")
    );
    csrf_auth
}

pub(super) async fn verify_completed(
    db: &Connection,
    address: SocketAddr,
    auth: &str,
    approval: &str,
) {
    let pending = request(
        address,
        "GET",
        "/api/v1/sessions/artifact/approval",
        auth,
        "",
    )
    .await;
    assert!(pending.starts_with("HTTP/1.1 200"), "{pending}");
    assert!(response_body(&pending).is_null());
    let (device, count): (String, u64) = db.query_row(
        "SELECT device_id, count(*) FROM audit_records WHERE approval_id=?1 AND action='approval.respond'",
        [approval], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!((device.as_str(), count), ("ordinary", 1));
}
