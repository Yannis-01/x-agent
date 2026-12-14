//! 会话级系统提示词替换链：`set_system_prompt` / `append_system_prompt` 对请求组装的影响。
//!
//! 替换链在 `context-prompt` 组装出基线之后求值：替换整体取代基线，追加段接在末尾，两项互相独立。

use super::*;
use context_management_contracts::context::ContextContext;

/// 主用例的会话标识。
const SESSION: &str = "s";

/// 挂载默认替身并取到会话 [`SESSION`] 的上下文句柄；同时登记第二个会话用于隔离断言。
async fn mounted_handle() -> (
    Runtime,
    Context,
    Arc<ContextService>,
    Arc<support::FakeSession>,
    ContextContext,
) {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
    let (runtime, root, context) = mounted(Arc::clone(&fake)).await;
    let handle = context
        .api
        .create_session_context(&SessionId::from(SESSION))
        .await
        .unwrap();
    (runtime, root, context, fake, handle)
}

/// 取出会话当前的系统提示段文本。
async fn prompt_of(handle: &ContextContext, session: &str) -> Vec<String> {
    let request = handle
        .get_request_context(
            &SessionId::from(session),
            None,
            model(),
            query_source(),
            None,
        )
        .await
        .unwrap();
    request
        .system
        .iter()
        .map(|block| block.text.clone())
        .collect()
}

#[tokio::test]
async fn set_system_prompt_replaces_the_assembled_baseline() {
    let (_runtime, _root, _context, _fake, handle) = mounted_handle().await;
    let session = SessionId::from(SESSION);

    handle
        .set_system_prompt(&session, Some("CUSTOM".into()))
        .await
        .unwrap();

    // 基线只有 FakePrompt 的 `SYS`：替换后整段被取代，不保留原有分段。
    assert_eq!(prompt_of(&handle, SESSION).await, ["CUSTOM"]);
}

#[tokio::test]
async fn append_system_prompt_keeps_the_baseline() {
    let (_runtime, _root, _context, _fake, handle) = mounted_handle().await;
    let session = SessionId::from(SESSION);

    handle
        .append_system_prompt(&session, Some("APPEND".into()))
        .await
        .unwrap();

    // 只追加不替换：基线原样保留，追加段作为最后一段。
    assert_eq!(prompt_of(&handle, SESSION).await, ["SYS", "APPEND"]);
}

#[tokio::test]
async fn replace_and_append_compose_replace_first_then_append() {
    let (_runtime, _root, _context, _fake, handle) = mounted_handle().await;
    let session = SessionId::from(SESSION);

    handle
        .append_system_prompt(&session, Some("APPEND".into()))
        .await
        .unwrap();
    handle
        .set_system_prompt(&session, Some("CUSTOM".into()))
        .await
        .unwrap();

    // 注册顺序不影响求值顺序：始终先替换、后追加。
    assert_eq!(prompt_of(&handle, SESSION).await, ["CUSTOM", "APPEND"]);
}

#[tokio::test]
async fn blank_text_clears_the_registered_entry() {
    let (_runtime, _root, _context, _fake, handle) = mounted_handle().await;
    let session = SessionId::from(SESSION);

    handle
        .set_system_prompt(&session, Some("CUSTOM".into()))
        .await
        .unwrap();
    // 空白文本与 `None` 同义：都表示清除该项，回到默认组装。
    handle
        .set_system_prompt(&session, Some("   ".into()))
        .await
        .unwrap();

    assert_eq!(prompt_of(&handle, SESSION).await, ["SYS"]);
}

#[tokio::test]
async fn clearing_one_entry_keeps_the_other() {
    let (_runtime, _root, _context, _fake, handle) = mounted_handle().await;
    let session = SessionId::from(SESSION);

    handle
        .set_system_prompt(&session, Some("CUSTOM".into()))
        .await
        .unwrap();
    handle
        .append_system_prompt(&session, Some("APPEND".into()))
        .await
        .unwrap();
    // 只清追加：替换必须保留，两项互相独立。
    handle.append_system_prompt(&session, None).await.unwrap();

    assert_eq!(prompt_of(&handle, SESSION).await, ["CUSTOM"]);
}

#[tokio::test]
async fn overrides_are_scoped_to_their_session() {
    let (_runtime, _root, context, fake, handle) = mounted_handle().await;
    let session = SessionId::from(SESSION);
    let second = SessionId::from("s2");
    fake.register(&second);
    context.api.create_session_context(&second).await.unwrap();

    handle
        .set_system_prompt(&session, Some("CUSTOM".into()))
        .await
        .unwrap();

    // 另一个会话不受影响：替换链按会话登记。
    assert_eq!(prompt_of(&handle, SESSION).await, ["CUSTOM"]);
    assert_eq!(prompt_of(&handle, "s2").await, ["SYS"]);
}

#[tokio::test]
async fn deleting_the_context_clears_the_override() {
    let (_runtime, _root, context, _fake, handle) = mounted_handle().await;
    let session = SessionId::from(SESSION);
    handle
        .set_system_prompt(&session, Some("CUSTOM".into()))
        .await
        .unwrap();

    context.api.delete_session_context(&session).await.unwrap();
    let restored = context.api.create_session_context(&session).await.unwrap();

    // 替换链属于会话上下文：释放后重新登记不应沿用旧提示词。
    assert_eq!(prompt_of(&restored, SESSION).await, ["SYS"]);
}

#[tokio::test]
async fn writing_an_override_on_an_unregistered_session_reports_session_not_found() {
    let (_runtime, _root, _context, _fake, handle) = mounted_handle().await;
    let ghost = SessionId::from("ghost");

    assert!(matches!(
        handle
            .set_system_prompt(&ghost, Some("CUSTOM".into()))
            .await,
        Err(ViewError::SessionNotFound)
    ));
    assert!(matches!(
        handle
            .append_system_prompt(&ghost, Some("APPEND".into()))
            .await,
        Err(ViewError::SessionNotFound)
    ));
}
