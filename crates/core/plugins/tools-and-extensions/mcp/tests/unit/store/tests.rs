//! 不依赖配置插件时，全局状态文件、项目文件和内存登记的读写。

use super::*;

fn stdio(command: &str) -> Value {
    serde_json::json!({ "type": "stdio", "command": command })
}

/// 把全局状态文件也放进临时目录，不读写真实主目录下的 `.cac.json`。
fn store_in(directory: &tempfile::TempDir) -> LocalConfigStore {
    LocalConfigStore::new(directory.path(), None)
        .with_state_file(directory.path().join(".cac.json"))
}

#[tokio::test]
async fn loads_sources_from_the_lowest_to_the_highest_priority() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join(".mcp.json"),
        serde_json::to_string(&serde_json::json!({
            "mcpServers": { "project": stdio("project"), "shared": stdio("from-project") }
        }))
        .unwrap(),
    )
    .unwrap();
    let store = store_in(&directory);

    let loaded = store.load().await.unwrap();
    let scopes: Vec<McpScope> = loaded.sources.iter().map(|source| source.scope).collect();
    assert_eq!(
        scopes,
        vec![McpScope::User, McpScope::Project, McpScope::Dynamic]
    );
    let project = loaded.sources[1].servers.clone();
    assert_eq!(project.len(), 2);
    assert_eq!(
        loaded.sources[1].config_path.as_deref(),
        Some(display_path(&directory.path().join(".mcp.json")).as_str())
    );
    assert!(loaded.policy.approve_all_project);
}

#[tokio::test]
async fn user_servers_come_from_the_global_state_file() {
    let directory = tempfile::tempdir().unwrap();
    // 这个文件里还有其他功能的字段。
    std::fs::write(
        directory.path().join(".cac.json"),
        r#"{"numStartups": 7, "mcpServers": {"user": {"type": "stdio", "command": "user"}}}"#,
    )
    .unwrap();
    let store = store_in(&directory);

    let loaded = store.load().await.unwrap();
    let user = &loaded.sources[0];
    assert_eq!(user.scope, McpScope::User);
    assert_eq!(user.servers.len(), 1);
    assert!(user.servers.contains_key("user"));
    assert_eq!(
        user.config_path.as_deref(),
        Some(display_path(&directory.path().join(".cac.json")).as_str())
    );
}

#[tokio::test]
async fn writing_the_state_file_keeps_its_other_fields() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(".cac.json");
    std::fs::write(&path, r#"{"numStartups": 7, "projects": {"a": {}}}"#).unwrap();
    let store = store_in(&directory);

    store
        .set_server(WritableScope::User, "new", Some(&stdio("new")))
        .await
        .unwrap();
    let value: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(value["numStartups"], 7_i64);
    assert_eq!(value["projects"], serde_json::json!({ "a": {} }));
    assert_eq!(value["mcpServers"]["new"]["command"], "new");

    store
        .set_server(WritableScope::User, "new", None)
        .await
        .unwrap();
    let value: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(value["numStartups"], 7_i64);
    assert_eq!(value["mcpServers"], serde_json::json!({}));

    // 临时文件不留在目录里。
    let leftovers: Vec<_> = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name != ".cac.json")
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[tokio::test]
async fn a_missing_state_file_starts_empty_and_is_created_on_write() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_in(&directory);

    let loaded = store.load().await.unwrap();
    assert!(loaded.sources[0].servers.is_empty());

    store
        .set_server(WritableScope::User, "first", Some(&stdio("first")))
        .await
        .unwrap();
    let value: Value =
        serde_json::from_str(&std::fs::read_to_string(directory.path().join(".cac.json")).unwrap())
            .unwrap();
    assert_eq!(
        value,
        serde_json::json!({ "mcpServers": { "first": stdio("first") } })
    );
}

#[tokio::test]
async fn a_broken_state_file_is_reported_with_its_location() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(".cac.json");
    std::fs::write(&path, "{ not json").unwrap();
    let store = store_in(&directory);
    let error = store.load().await.unwrap_err();
    assert!(
        matches!(error, McpError::Invalid(ref message) if message.contains(".cac.json") && message.contains("not valid JSON")),
        "{error:?}"
    );

    std::fs::write(&path, r#"{"mcpServers": []}"#).unwrap();
    let error = store.load().await.unwrap_err();
    assert!(
        matches!(error, McpError::Invalid(ref message) if message.contains("`mcpServers` is not an object")),
        "{error:?}"
    );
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
    let store = store_in(&directory);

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
    assert_eq!(loaded.sources[1].servers.len(), 1);
}

#[tokio::test]
async fn dynamic_entries_live_only_in_memory() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_in(&directory);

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
async fn local_settings_need_the_settings_service() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_in(&directory);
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
        .set_list(WritableScope::User, ListKey::Disabled, &["x".to_owned()])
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
    let store = store_in(&directory);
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
