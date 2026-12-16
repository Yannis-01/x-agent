//! `context-persist` 的装配测试：插件发布 `ContextPersistService`、向 `SessionMediaService` 注册
//! 工具结果空间策略，并在 `AfterTurnEnd` 上把超阈值的工具结果落盘为会话媒体、把
//! `<persisted-output>` 预览写回消息视图。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use agent_runtime_contracts::execution_and_scheduling::ModelRef as AgentModelRef;
use agent_runtime_contracts::execution_and_scheduling::{
    AgentContext, AgentPresenter, LoopPayload,
};
use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopLifecycleHook, LoopLifecycleStage,
};
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::plugin::codeagent::context_persist::ContextPersistPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_media::{
    SessionMediaConfig, SessionMediaPlugin,
};
use context_management_contracts::ToolCallId;
use context_management_contracts::context::service::ContextPersistService;
use context_management_contracts::session::service::SessionMediaService;
use context_management_contracts::session::session_media::{MediaFilter, MediaMeta, MediaType};
use context_management_contracts::session::{
    ConversationMessageExt, CreateSessionParams, Message, MessageBlock, SessionApi,
};
use cordis_plugin_sdk::{Context, FiberHandle, PreparedPlugin, Runtime, Service};
use serde_json::{Value, json};
use tokio::runtime::Handle;

use super::support;

/// 会话媒体要求 UUID 形状的会话 ID。
const SID: &str = "11111111-1111-4111-8111-111111111111";

/// 装配好的运行时与插件代次。
struct Mounted {
    runtime: Runtime,
    _fibers: Vec<FiberHandle>,
    session: Arc<support::FakeSession>,
}

impl Mounted {
    async fn start(config_home: &Path) -> Self {
        let runtime = Runtime::new(Handle::current());
        let context = runtime.context();
        let session = Arc::new(support::FakeSession::new());
        let mut fibers = Vec::new();
        fibers.push(
            context
                .spawn(
                    PreparedPlugin::prepare(support::FakeSessionPlugin, Arc::clone(&session))
                        .expect("prepare session"),
                )
                .await
                .expect("mount session"),
        );
        fibers.push(
            context
                .spawn(
                    PreparedPlugin::prepare(
                        SessionMediaPlugin,
                        SessionMediaConfig {
                            config_home: config_home.to_owned(),
                            enforce_interval: Some(Duration::from_millis(20_u64)),
                            event_writer: Default::default(),
                        },
                    )
                    .expect("prepare session-media"),
                )
                .await
                .expect("mount session-media"),
        );
        fibers.push(
            context
                .spawn(
                    PreparedPlugin::prepare(ContextPersistPlugin, ())
                        .expect("prepare context-persist"),
                )
                .await
                .expect("mount context-persist"),
        );
        Self {
            runtime,
            _fibers: fibers,
            session,
        }
    }

    fn root(&self) -> Context {
        self.runtime.context()
    }

    fn media(&self) -> Arc<SessionMediaService> {
        self.root()
            .service_snapshot::<SessionMediaService>()
            .expect("session-media service")
    }

    fn persist_service(&self) -> Arc<ContextPersistService> {
        self.root()
            .service_snapshot::<ContextPersistService>()
            .expect("context-persist service")
    }

    /// 在会话视图里追加一条助手工具调用与一条工具结果。
    async fn append_tool_result(&self, tool_use_id: &str, tool_name: &str, content: Value) {
        let session_id = context_management_contracts::SessionId::from(SID);
        self.session
            .append_message(
                &session_id,
                Message::Assistant(ConversationMessageExt::new(vec![MessageBlock::ToolUse {
                    id: ToolCallId::new(tool_use_id.to_owned()),
                    name: tool_name.to_owned(),
                    input: json!({}),
                }])),
                None,
            )
            .await
            .expect("append tool use");
        self.session
            .append_message(
                &session_id,
                Message::Tool(ConversationMessageExt::new(vec![
                    MessageBlock::ToolResult {
                        tool_use_id: ToolCallId::new(tool_use_id.to_owned()),
                        content,
                        is_error: false,
                    },
                ])),
                None,
            )
            .await
            .expect("append tool result");
    }

    /// 派发一次 `AfterTurnEnd`：插件在该时点扫描会话视图。
    async fn turn_end(&self) {
        let hook = LoopLifecycleHook {
            session_id: context_management_contracts::SessionId::from(SID),
            run_id: "run-1".into(),
            turn_id: Some("turn-1".into()),
            stage: LoopLifecycleStage::AfterTurnEnd,
            payload: LoopPayload {
                agent_context: Arc::new(AgentContext {
                    presenter: AgentPresenter {
                        model: Some(AgentModelRef::new("test", "model-x")),
                        ..Default::default()
                    },
                    ..Default::default()
                }),
                ..Default::default()
            },
            run_usage: Default::default(),
            turn_usage: None,
        };
        self.root()
            .waterfall::<LoopLifecycleWaterfall, _, _>(hook, |_| async move {
                Ok::<_, cordis_plugin_sdk::CallbackError>(LoopPayload::default())
            })
            .await
            .expect("lifecycle waterfall");
    }

    fn tool_result_text(&self) -> String {
        let session_id = context_management_contracts::SessionId::from(SID);
        let view = self
            .session
            .get_session_messages(&session_id, None)
            .expect("session view");
        view.messages
            .iter()
            .find_map(|message| match message {
                Message::Tool(body) => body.content.iter().find_map(|block| match block {
                    MessageBlock::ToolResult { content, .. } => content.as_str().map(str::to_owned),
                    _ => None,
                }),
                _ => None,
            })
            .expect("tool result")
    }
}

fn session_dir(config_home: &Path) {
    let directory = config_home.join("projects").join("project").join(SID);
    std::fs::create_dir_all(directory).expect("session directory");
}

fn tool_result_filter() -> MediaFilter {
    MediaFilter {
        media_type: Some(MediaType::Plain),
        subtype: Some("tool_result".to_owned()),
        ..MediaFilter::default()
    }
}

async fn tool_results(media: &Arc<SessionMediaService>) -> Vec<MediaMeta> {
    media
        .api
        .list_media(None, &tool_result_filter())
        .await
        .expect("list tool results")
}

async fn wait_for_tool_results(
    media: &Arc<SessionMediaService>,
    expected: usize,
) -> Vec<MediaMeta> {
    tokio::time::timeout(Duration::from_secs(5_u64), async {
        loop {
            let entries = tool_results(media).await;
            if entries.len() >= expected {
                return entries;
            }
            tokio::time::sleep(Duration::from_millis(20_u64)).await;
        }
    })
    .await
    .expect("tool results become visible before the timeout")
}

async fn create_session(mounted: &Mounted) {
    mounted
        .session
        .create_session(CreateSessionParams {
            session_id: Some(context_management_contracts::SessionId::from(SID)),
            ..Default::default()
        })
        .await
        .expect("create session");
}

#[tokio::test]
async fn publishes_service_and_persists_large_tool_result() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path());
    let mounted = Mounted::start(home.path()).await;
    assert_eq!(ContextPersistService::NAME, "codeagent.context.persist");
    let _service = mounted.persist_service();
    create_session(&mounted).await;
    mounted
        .append_tool_result("tool-1", "Bash", Value::String("x".repeat(12_000_usize)))
        .await;
    mounted.turn_end().await;

    let entries = wait_for_tool_results(&mounted.media(), 1_usize).await;
    assert_eq!(entries.len(), 1_usize);
    assert_eq!(entries[0].size_bytes, 12_000_u64);
    // 消息历史只留预览块与路径。
    let text = mounted.tool_result_text();
    assert!(
        text.starts_with("<persisted-output>"),
        "preview block: {text}"
    );
    assert!(text.contains("Preview"));
}

#[tokio::test]
async fn preview_reference_uses_forward_slashes_and_points_to_the_file() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path());
    let mounted = Mounted::start(home.path()).await;
    let _service = mounted.persist_service();
    create_session(&mounted).await;
    mounted
        .append_tool_result("tool-1", "Bash", Value::String("x".repeat(12_000_usize)))
        .await;
    mounted.turn_end().await;
    wait_for_tool_results(&mounted.media(), 1_usize).await;

    // 反斜杠进模型请求的 JSON 后会被转义，模型照抄回工具参数时容易转义错；引用统一用正斜杠。
    let path = reference_path(&mounted.tool_result_text());
    assert!(!path.contains('\\'), "reference path: {path}");
    assert!(Path::new(&path).is_file(), "reference path: {path}");
}

/// 预览块里 `saved to:` 之后、换行之前的路径。
fn reference_path(block: &str) -> String {
    block
        .split("saved to: ")
        .nth(1)
        .and_then(|rest| rest.split('\n').next())
        .expect("reference path")
        .to_owned()
}

#[tokio::test]
async fn small_and_exempt_results_are_not_persisted() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path());
    let mounted = Mounted::start(home.path()).await;
    create_session(&mounted).await;
    mounted
        .append_tool_result("tool-small", "Bash", Value::String("ok".to_owned()))
        .await;
    // Read 声明无大小上限（Infinity 豁免）。
    mounted
        .append_tool_result("tool-read", "Read", Value::String("y".repeat(12_000_usize)))
        .await;
    mounted.turn_end().await;
    tokio::time::sleep(Duration::from_millis(50_u64)).await;
    assert!(tool_results(&mounted.media()).await.is_empty());
}

#[tokio::test]
async fn image_tool_result_is_skipped() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path());
    let mounted = Mounted::start(home.path()).await;
    create_session(&mounted).await;
    mounted
        .append_tool_result(
            "tool-image",
            "Bash",
            json!([
                {"type": "text", "text": "screenshot attached"},
                {"type": "image", "source": {"type": "base64", "data": "..."}}
            ]),
        )
        .await;
    mounted.turn_end().await;
    tokio::time::sleep(Duration::from_millis(50_u64)).await;
    assert!(tool_results(&mounted.media()).await.is_empty());
}

#[tokio::test]
async fn repeated_turns_are_idempotent() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path());
    let mounted = Mounted::start(home.path()).await;
    create_session(&mounted).await;
    mounted
        .append_tool_result("tool-1", "Bash", Value::String("x".repeat(12_000_usize)))
        .await;
    mounted.turn_end().await;
    mounted.turn_end().await;
    let entries = wait_for_tool_results(&mounted.media(), 1_usize).await;
    assert_eq!(entries.len(), 1_usize, "已落盘的结果不重复写");
    assert!(mounted.tool_result_text().starts_with("<persisted-output>"));
}
