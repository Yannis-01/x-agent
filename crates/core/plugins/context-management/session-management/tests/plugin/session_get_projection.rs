//! `post/session/get` 的接线测试：真实挂载 transcript / session-meta / 会话插件，写入元数据后
//! 查询会话对象，断言：
//! - `firstPrompt` / `customTitle` / `gitBranch` 由 session-meta 在 waterfall 上补齐，会话端点
//!   本身不解析这些元数据键；
//! - 没有元数据时这三个键保持缺席（不写 `null` 冒充"确定没有"）；
//! - 本栈没有挂 context，所以 `tokens` 不在会话插件的职责里、保持缺席（它由 context 在同一
//!   waterfall 上补齐，见 `tests/codeagent_context.rs`）。

use std::collections::BTreeMap;
use std::path::Path;

use agent_plugin_http::Method;
use context_management_contracts::session::CreateSessionParams;
use context_management_contracts::session::service::{SessionMetaService, SessionService};
use context_management_contracts::session::session_meta::{
    MetaValue, SESSION_METADATA_FIELD, SESSION_METADATA_PLUGIN, SetSessionMetaParams,
};
use context_management_contracts::session::session_meta_gitbranch::{
    GIT_BRANCH, GIT_BRANCH_PLUGIN_NAME,
};
use core_contracts::SessionId;

use super::support::http::call;
use super::support::mount::mount_stack_with_http;

/// `/api/v1/session/{sessionID}` 的路由键。
const GET: (Method, &str) = (Method::GET, "/api/v1/session/{sessionID}");
const LIST: (Method, &str) = (Method::GET, "/api/v1/session");

/// 写一项会话元数据（离线写入：会话可能尚未在本进程打开）。
async fn write_meta(
    meta: &SessionMetaService,
    session_id: &SessionId,
    plugin_name: &str,
    name: &str,
    value: MetaValue,
) {
    meta.api
        .set_session_meta_detached(SetSessionMetaParams {
            session_id: session_id.clone(),
            plugin_name: plugin_name.to_owned(),
            name: name.to_owned(),
            value,
            operation_id: None,
            expected_revision: None,
            expected_metadata_projection_revision: None,
        })
        .await
        .expect("session metadata write should commit");
}

/// 建一个会话；`directory` 是它的工作目录。
async fn create_session(sessions: &SessionService, directory: &Path) -> SessionId {
    std::fs::create_dir_all(directory).expect("session directory");
    let created = sessions
        .api
        .create_session(CreateSessionParams {
            session_id: None,
            cwd: Some(directory.to_path_buf()),
            workspace_id: None,
            parent_session_id: None,
            agent: None,
            model: None,
            permission: None,
            permission_mode: None,
            set_current_as_parent: false,
            dispose_session_id: None,
            disable_persistence: false,
            params: BTreeMap::new(),
        })
        .await
        .expect("session creation should succeed");
    created.context.session_id
}

/// SDV for the metadata-backed fields of a queried session.
/// # Brief
/// The session endpoint itself knows no metadata keys: `firstPrompt`, `customTitle` and `gitBranch`
/// appear because session-meta fills them on `post/session/get`. A session whose metadata has none of
/// them omits the keys, and the accumulated token totals come from the assistant usage.
#[tokio::test]
async fn session_get_carries_the_metadata_backed_fields() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let stack = mount_stack_with_http(dir.path(), None).await;
    let sessions = stack.service::<SessionService>();
    let meta = stack.service::<SessionMetaService>();
    let session_id = create_session(&sessions, &dir.path().join("project")).await;

    write_meta(
        &meta,
        &session_id,
        context_management_contracts::session::session_meta_title::TITLE_PLUGIN_NAME,
        "first_prompt",
        serde_json::json!("帮我看看这个报错"),
    )
    .await;
    write_meta(
        &meta,
        &session_id,
        context_management_contracts::session::session_meta_title::TITLE_PLUGIN_NAME,
        "custom_title",
        serde_json::json!("压缩失败排查"),
    )
    .await;
    write_meta(
        &meta,
        &session_id,
        GIT_BRANCH_PLUGIN_NAME,
        GIT_BRANCH,
        serde_json::json!("feature/x"),
    )
    .await;
    let path = format!("/api/v1/session/{session_id}");
    let (status, body) = call(
        &stack.http.clone().expect("http recorder"),
        GET,
        &path,
        None,
    )
    .await;
    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(body["firstPrompt"], serde_json::json!("帮我看看这个报错"));
    assert_eq!(body["customTitle"], serde_json::json!("压缩失败排查"));
    assert_eq!(body["gitBranch"], serde_json::json!("feature/x"));
    assert_eq!(body["metadata"], serde_json::json!({}));
    // 这个栈没有挂 context：累计用量不由会话插件补，键保持缺席。
    assert!(body.get("tokens").is_none(), "{body}");
}

/// SDV for a session without any metadata-backed field.
/// # Brief
/// A session that never wrote these keys keeps them absent: the response must not claim "no branch"
/// or "no title" for facts that were never recorded.
#[tokio::test]
async fn session_get_omits_fields_without_metadata() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let stack = mount_stack_with_http(dir.path(), None).await;
    let sessions = stack.service::<SessionService>();
    let session_id = create_session(&sessions, &dir.path().join("project")).await;

    let path = format!("/api/v1/session/{session_id}");
    let (status, body) = call(
        &stack.http.clone().expect("http recorder"),
        GET,
        &path,
        None,
    )
    .await;
    assert_eq!(status, 200_u16, "{body}");
    for absent in ["firstPrompt", "customTitle", "gitBranch", "tokens"] {
        assert!(body.get(absent).is_none(), "{absent}: {body}");
    }
}

/// SDV for user metadata projection on `session.get` and `session.list`.
/// # Brief
/// The `session:metadata` JSON object is flattened into the response `metadata` of both endpoints;
/// internal plugin fields appear in their own top-level fields, not in `metadata`.
#[tokio::test]
async fn session_get_and_list_flatten_only_the_user_metadata() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let stack = mount_stack_with_http(dir.path(), None).await;
    let sessions = stack.service::<SessionService>();
    let meta = stack.service::<SessionMetaService>();
    let session_id = create_session(&sessions, &dir.path().join("project")).await;

    write_meta(
        &meta,
        &session_id,
        SESSION_METADATA_PLUGIN,
        SESSION_METADATA_FIELD,
        serde_json::json!({"desktop_session_id": "desktop-1", "count": 2}),
    )
    .await;
    write_meta(
        &meta,
        &session_id,
        context_management_contracts::session::session_meta_title::TITLE_PLUGIN_NAME,
        "first_prompt",
        serde_json::json!("hello"),
    )
    .await;
    sessions
        .api
        .append_message(
            &session_id,
            super::support::user_message("m1", "hello"),
            None,
        )
        .await
        .expect("materialize the session for listing");
    let expected = serde_json::json!({"desktop_session_id": "desktop-1", "count": 2});
    let http = stack.http.clone().expect("http recorder");

    let (status, body) = call(&http, GET, &format!("/api/v1/session/{session_id}"), None).await;
    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(body["metadata"], expected, "{body}");
    assert_eq!(body["firstPrompt"], serde_json::json!("hello"));

    let (status, listed) = call(&http, LIST, "/api/v1/session", None).await;
    assert_eq!(status, 200_u16, "{listed}");
    let item = listed
        .as_array()
        .and_then(|items| items.iter().find(|item| item["id"] == session_id.as_str()))
        .unwrap_or_else(|| panic!("created session must be listed: {listed}"));
    assert_eq!(item["metadata"], expected, "{item}");
}
