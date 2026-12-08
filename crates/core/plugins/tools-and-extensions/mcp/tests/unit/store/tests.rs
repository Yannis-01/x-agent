//! 不依赖配置插件时，项目文件和内存登记的读写。

use super::*;

fn stdio(command: &str) -> Value {
    serde_json::json!({ "type": "stdio", "command": command })
}

#[tokio::test]
async fn loads_the_project_file_in_priority_order() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join(".mcp.json"),
        serde_json::to_string(&serde_json::json!({
            "mcpServers": { "project": stdio("project"), "shared": stdio("from-project") }
        }))
        .unwrap(),
    )
    .unwrap();
    let store = LocalConfigStore::new(directory.path(), None);

    let loaded = store.load().await.unwrap();
    let scopes: Vec<McpScope> = loaded.sources.iter().map(|source| source.scope).collect();
    assert_eq!(scopes, vec![McpScope::Project, McpScope::Dynamic]);
    let project = loaded.sources[0].servers.clone();
    assert_eq!(project.len(), 2);
    assert_eq!(
        loaded.sources[0].config_path.as_deref(),
        Some(display_path(&directory.path().join(".mcp.json")).as_str())
    );
    assert!(loaded.policy.approve_all_project);
}

#[tokio::test]
async fn writes_the_project_file_without_touching_other_content() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(".mcp.json");
    std::fs::write(
        &path,
        r#"{"mcpServers": {"old": {"type": "stdio", "command": "old"}}, "other": 1}"#,
    )
    .unwrap();
    let store = LocalConfigStore::new(directory.path(), None);

    store
        .set_server(WritableScope::Project, "new", Some(&stdio("new")))
        .await
        .unwrap();
    store
        .set_server(WritableScope::Project, "old", None)
        .await
        .unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["other"], 1_i32);
    assert_eq!(value["mcpServers"].as_object().unwrap().len(), 1);
    assert!(value["mcpServers"].get("new").is_some());
    // 临时文件不留在目录里。
    let leftovers: Vec<_> = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name != ".mcp.json")
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    let loaded = store.load().await.unwrap();
    assert_eq!(loaded.sources[0].servers.len(), 1);
}

#[tokio::test]
async fn dynamic_entries_live_only_in_memory() {
    let directory = tempfile::tempdir().unwrap();
    let store = LocalConfigStore::new(directory.path(), None);

    store.add_dynamic("ephemeral", stdio("ephemeral"));
    let loaded = store.load().await.unwrap();
    let dynamic = loaded.sources.last().unwrap();
    assert_eq!(dynamic.scope, McpScope::Dynamic);
    assert_eq!(dynamic.servers.len(), 1);
    assert!(!directory.path().join(".mcp.json").exists());

    store.remove_dynamic("ephemeral");
    let loaded = store.load().await.unwrap();
    assert!(loaded.sources.last().unwrap().servers.is_empty());
}

#[tokio::test]
async fn settings_scopes_need_the_settings_service() {
    let directory = tempfile::tempdir().unwrap();
    let store = LocalConfigStore::new(directory.path(), None);
    let error = store
        .set_server(WritableScope::Local, "x", Some(&stdio("x")))
        .await
        .unwrap_err();
    assert!(matches!(error, McpError::Unsupported(_)));
    let error = store
        .set_list(WritableScope::Local, ListKey::Disabled, &["x".to_owned()])
        .await
        .unwrap_err();
    assert!(matches!(error, McpError::Unsupported(_)));
    let error = store
        .set_list(WritableScope::Project, ListKey::Disabled, &["x".to_owned()])
        .await
        .unwrap_err();
    assert!(matches!(error, McpError::Unsupported(_)));
}

#[tokio::test]
async fn unreadable_project_files_are_reported_not_hidden() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join(".mcp.json"), "{ not json").unwrap();
    let store = LocalConfigStore::new(directory.path(), None);
    let error = store.load().await.unwrap_err();
    assert!(matches!(error, McpError::Invalid(message) if message.contains("not valid JSON")));
}

#[test]
fn only_file_scopes_can_be_written() {
    assert_eq!(
        WritableScope::try_from(McpScope::User).unwrap(),
        WritableScope::User
    );
    assert_eq!(
        WritableScope::try_from(McpScope::Local).unwrap(),
        WritableScope::Local
    );
    assert_eq!(
        WritableScope::try_from(McpScope::Project).unwrap(),
        WritableScope::Project
    );
    for scope in [
        McpScope::Dynamic,
        McpScope::Enterprise,
        McpScope::Additional,
    ] {
        let error: Result<WritableScope, McpError> = scope.try_into();
        assert!(matches!(error, Err(McpError::Unsupported(_))), "{scope:?}");
    }
}
