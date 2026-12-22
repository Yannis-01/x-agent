//! `context` 与 `session` 两个真实插件挂载后的恢复行为：会话被回收（关闭）后仍留在转录里，
//! context 侧随之忘记它，下一次使用经 `create_session_context` 恢复，而不是新建并追加第二条 init。

use super::{codeagent_session::mount_all_with_http, support};
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::session::codec::{Projected, project};
use codeagent_plugin_session_management::plugin::codeagent::context::{
    ContextPlugin, ContextPluginConfig,
};
use codeagent_plugin_session_management::plugin::codeagent::context_prompt::ContextPromptPlugin;
use context_management_contracts::QuerySource;
use context_management_contracts::context::RequestContext;
use context_management_contracts::context::service::ContextService;
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session::CreateSessionParams;
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::transcript::{ReadParams, TranscriptTarget};
use cordis_plugin_sdk::{FiberHandle, PreparedPlugin, Runtime};
use core_contracts::SessionId;
use model_access_contracts::inference::MessageContent;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// 转录存储只接受 UUID 形状的会话 ID。
const SESSION_ID: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";

/// 挂载真实插件栈（transcript / session-meta / session），再挂 `context-prompt` 与 `context`。
/// 返回的句柄须存活到用例结束，结束时经 [`dispose`] 逆序卸载。
async fn mount_with_context(dir: &Path) -> (Runtime, Vec<FiberHandle>) {
    let (runtime, mut fibers, _seen) =
        mount_all_with_http(dir, support::test_config(dir), None).await;
    let ctx = runtime.context();
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(ContextPromptPlugin, ()).unwrap())
            .await
            .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(ContextPlugin, ContextPluginConfig::default()).unwrap())
            .await
            .unwrap(),
    );
    (runtime, fibers)
}

async fn dispose(fibers: Vec<FiberHandle>) {
    for fiber in fibers.into_iter().rev() {
        fiber.dispose().await.unwrap();
    }
}

/// 轮询直到 context 对该会话的登记状态等于 `registered`；超过 5 秒视为失败。
async fn wait_registration(
    context: &Arc<ContextService>,
    session_id: &SessionId,
    registered: bool,
) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let is_registered = matches!(
                context.api.get_session_context(session_id).await,
                Ok(Some(_))
            );
            if is_registered == registered {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("timed out waiting for the context registration to change");
}

/// 转录里 init 条目的条数。
async fn init_entries(transcript: &TranscriptService, session_id: &SessionId) -> usize {
    transcript
        .api
        .read_events(
            &TranscriptTarget::Session(session_id.clone()),
            &ReadParams::default(),
        )
        .await
        .unwrap()
        .iter()
        .filter(|record| matches!(project(&record.entry), Projected::Init(_)))
        .count()
}

/// 请求上下文里各条消息的文本；只接受单段文本的消息（本文件写入的都是这种消息）。
fn texts(request: &RequestContext) -> Vec<String> {
    request
        .messages
        .iter()
        .map(|message| match &message.content {
            MessageContent::Text(text) => text.clone(),
            other => panic!("expected a text message, got {other:?}"),
        })
        .collect()
}

#[tokio::test]
async fn create_session_context_restores_a_persisted_session_without_a_second_init() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, fibers) = mount_with_context(dir.path()).await;
    let ctx = runtime.context();
    let sessions = ctx.service_snapshot::<SessionService>().unwrap();
    let context = ctx.service_snapshot::<ContextService>().unwrap();
    let transcript = ctx.service_snapshot::<TranscriptService>().unwrap();
    let sid = SessionId::from(SESSION_ID);
    sessions
        .api
        .create_session(CreateSessionParams {
            session_id: Some(sid.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    sessions
        .api
        .append_message(&sid, support::user_message("m1", "earlier"), None)
        .await
        .unwrap();
    // 会话关闭后离开内存，转录连同 init 条目保留。
    sessions.api.close_session(&sid, None).await.unwrap();
    // 本插件重启后不认识这个会话。
    context.api.delete_session_context(&sid).await.unwrap();

    context.api.create_session_context(&sid).await.unwrap();

    assert_eq!(
        init_entries(&transcript, &sid).await,
        1,
        "restoring a persisted session must not append a second init entry"
    );
    let view = sessions.api.get_session_messages(&sid, None).unwrap();
    assert_eq!(
        view.messages
            .iter()
            .map(|m| m.head().id.0.as_str())
            .collect::<Vec<_>>(),
        ["m1"],
        "the restored session must expose the messages recorded before it left memory"
    );
    dispose(fibers).await;
}

#[tokio::test]
async fn a_closed_session_is_forgotten_by_the_context_and_restored_on_its_next_use() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, fibers) = mount_with_context(dir.path()).await;
    let ctx = runtime.context();
    let sessions = ctx.service_snapshot::<SessionService>().unwrap();
    let context = ctx.service_snapshot::<ContextService>().unwrap();
    let transcript = ctx.service_snapshot::<TranscriptService>().unwrap();
    let sid = SessionId::from(SESSION_ID);
    sessions
        .api
        .create_session(CreateSessionParams {
            session_id: Some(sid.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    wait_registration(&context, &sid, true).await;
    sessions
        .api
        .append_message(&sid, support::user_message("m1", "earlier"), None)
        .await
        .unwrap();
    // 会话关闭后离开内存，转录保留。
    sessions.api.close_session(&sid, None).await.unwrap();
    wait_registration(&context, &sid, false).await;

    // 运行时的流程：读不到上下文就 `create_session_context`，这里必须恢复而不是新建。
    let handle = context.api.create_session_context(&sid).await.unwrap();
    let request = handle
        .get_request_context(
            &sid,
            None,
            support::model_ref("test-model"),
            QuerySource("main".into()),
            None,
        )
        .await
        .unwrap();

    assert_eq!(texts(&request), ["earlier"]);
    assert_eq!(init_entries(&transcript, &sid).await, 1);
    dispose(fibers).await;
}
