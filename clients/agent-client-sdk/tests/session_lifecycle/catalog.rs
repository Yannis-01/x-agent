//! 用真实回环服务核对 SDK 游标编码和 CLI 列表入口。

use super::*;

#[tokio::test]
async fn session_list_returns_titles_and_round_trips_a_unicode_cursor() {
    let data = tempfile::tempdir().unwrap();
    let service = TestService::start(data.path()).await;
    let client = Client::connect(service.address, Some(TOKEN)).await.unwrap();
    for (request, title) in [("a-会话/%&", "第一个会话"), ("z", "最后一个会话")] {
        client
            .create_session(&CreateSession {
                request_id: request.into(),
                idempotency_key: request.into(),
                workspace_id: "workspace-local".into(),
                title: title.into(),
                config_profile: "config-default".into(),
            })
            .await
            .unwrap();
    }
    let first = client.list_sessions(None, 1).await.unwrap();
    assert_eq!(first.sessions[0].title.as_deref(), Some("第一个会话"));
    let after = first.next_after.unwrap();
    let second = client.list_sessions(Some(&after), 1).await.unwrap();
    assert_eq!(second.sessions[0].title.as_deref(), Some("最后一个会话"));
    let deadline = second.sessions[0].retention_until.as_deref().unwrap();
    assert!(deadline.ends_with('Z'));
    assert!(second.next_after.is_none());
    let receipt = cli(service.address, &["session", "list", "--after", &after]).await;
    assert_eq!(
        receipt["sessions"][0]["session_id"],
        second.sessions[0].session_id
    );
    assert_eq!(receipt["sessions"][0]["retention_until"], deadline);
    service.finish().await;
}

#[test]
fn sdk_accepts_a_catalog_page_without_a_retention_deadline() {
    let legacy = serde_json::json!({"sessions": [{"session_id": "a", "workspace_id": "w",
        "title": null, "state": "Active", "state_version": 0, "updated_at": "now"}], "next_after": null});
    let page: agent_client_sdk::SessionCatalogPage =
        serde_json::from_value(legacy.clone()).unwrap();
    assert!(page.sessions[0].retention_until.is_none());
    assert_eq!(serde_json::to_value(page).unwrap(), legacy);
}
