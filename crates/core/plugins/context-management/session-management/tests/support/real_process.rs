//! 真实插件栈的「进程」夹具：转录 + JSONL 存储 + session + context（可选 HTTP 路由）。
//!
//! 每个 `Process` 是一组真实插件代次；`shutdown` 后在同一份配置根目录上重新 `boot`，模拟
//! 进程重启后只凭磁盘恢复。测试替身只有提示词与模型：会话、转录、上下文都走真实实现。

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use agent_runtime_contracts::execution_and_scheduling::{
    AgentOptions, Prompt, RunAgentRequest, SubmissionOutcome,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use codeagent_plugin_configuration_and_feature_flags::SettingsPlugin;
use codeagent_plugin_configuration_and_feature_flags::settings::SettingsPaths;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::session_meta::SessionMetaConfig;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::codeagent::transcript_jsonl::{
    JsonlStore, JsonlStoreConfig, SharedJsonlStore,
};
use codeagent_plugin_session_management::plugin::codeagent::context::{
    ContextPlugin, ContextPluginConfig,
};
use codeagent_plugin_session_management::plugin::codeagent::context_attachments::ContextAttachmentsPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session::SessionPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta::SessionMetaPlugin;
use codeagent_plugin_session_management::plugin::codeagent::transcript_jsonl::scan_facts_service;
use context_management_contracts::session::Message;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session::CreateSessionParams;
use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::{Context, FiberHandle, FiberState, Plugin, ResourceError, Runtime};
use core_contracts::SessionId;
use model_access_contracts::inference::{AdapterMessage, ContentBlock, MessageContent, Role};

use crate::support;
use crate::support::loop_model::AdapterCallLog;

/// 单测写盘上限：只用来构造零延迟的写入配置。
const WRITE_LIMIT: usize = 100 * 1024 * 1024;

/// 一次「进程」：真实插件栈和它的运行时。结束时经 [`Process::shutdown`] 逆序卸载。
pub struct Process {
    fibers: Vec<FiberHandle>,
    /// 根上下文：测试从它解析服务、挂载额外插件。
    pub root: Context,
    runtime: Runtime,
}

impl Process {
    /// 会话服务。
    pub fn sessions(&self) -> Arc<SessionService> {
        self.root
            .service_snapshot::<SessionService>()
            .expect("the session plugin publishes its service")
    }

    /// 断言已挂载的插件都已启动：缺依赖的插件会一直停在 `Pending`，只检查「没有失败」
    /// 会把从未启动的插件静默放过。
    pub fn assert_started(&self) {
        for fiber in &self.fibers {
            let snapshot = fiber.state();
            assert!(
                !matches!(snapshot.state, FiberState::Pending),
                "plugin {} is still pending, missing {:?}: {:?}",
                snapshot.plugin_name,
                snapshot.missing_dependencies,
                snapshot.failure
            );
        }
    }

    /// 逆序卸载全部插件，再释放运行时：模拟进程退出。
    pub async fn shutdown(mut self) {
        for fiber in self.fibers.drain(..).rev() {
            fiber.dispose().await.expect("the plugin stops");
        }
        drop(self.runtime);
    }
}

/// 在配置根目录 `home` 上启动一个进程：真实插件栈，会话文件写在 `home/projects` 下。
pub async fn boot(home: &Path, routes: Option<support::http::RecordedRoutes>) -> Process {
    boot_with_settings(home, routes, None).await
}

/// 与 [`boot`] 相同，但可先挂真实的设置插件：`user_settings` 是用户设置文件的内容，
/// `showPreCompactMessages` / `compressRangeEnabled` 之类按真实配置模块的默认值与合并规则生效。
pub async fn boot_with_settings(
    home: &Path,
    routes: Option<support::http::RecordedRoutes>,
    user_settings: Option<&str>,
) -> Process {
    let (runtime, root) = support::runtime();
    let mut fibers = Vec::new();
    if let Some(routes) = routes {
        fibers.push(
            root.plugin(support::http::FakeHttpPlugin { routes }, ())
                .await
                .unwrap(),
        );
    }
    fibers.push(root.plugin(Transcript::new(), ()).await.unwrap());
    let store = Arc::new(JsonlStore::with_test_write_settings(
        JsonlStoreConfig::new(home),
        Duration::ZERO,
        WRITE_LIMIT,
    ));
    fibers.push(
        root.plugin(ScanFactsPlugin(Arc::clone(&store)), ())
            .await
            .unwrap(),
    );
    root.service_snapshot::<TranscriptService>()
        .unwrap()
        .api
        .register_store(Box::new(SharedJsonlStore::new(store)))
        .expect("a fresh transcript accepts its first backend");
    fibers.push(
        root.plugin(
            SessionMetaPlugin,
            SessionMetaConfig {
                db_path: Some(home.join("session_meta.db")),
                ..Default::default()
            },
        )
        .await
        .unwrap(),
    );
    if let Some(body) = user_settings {
        let user_dir = home.join("settings").join("user");
        fs::create_dir_all(&user_dir).unwrap();
        fs::write(user_dir.join("settings.json"), body).unwrap();
        let paths = SettingsPaths {
            home_dir: home.join("settings"),
            user_dir,
            additional_dir: None,
        };
        fibers.push(root.plugin(SettingsPlugin, Some(paths)).await.unwrap());
    }
    fibers.push(
        root.plugin(SessionPlugin, support::test_config(home))
            .await
            .unwrap(),
    );
    fibers.push(
        root.plugin(
            support::prompt::FakePromptPlugin,
            support::prompt::FakePrompt::new("SYS"),
        )
        .await
        .unwrap(),
    );
    fibers.push(root.plugin(ContextAttachmentsPlugin, ()).await.unwrap());
    fibers.push(
        root.plugin(ContextPlugin, ContextPluginConfig::default())
            .await
            .unwrap(),
    );
    Process {
        fibers,
        root,
        runtime,
    }
}

/// 测试装配：把 JsonlStore 的列表扫描事实以 Cordis 服务发布，覆盖生产 `transcript-jsonl` 的接线。
struct ScanFactsPlugin(Arc<JsonlStore>);

impl Plugin for ScanFactsPlugin {
    type Config = ();
    type Input = Arc<JsonlStore>;
    type PrepareError = std::convert::Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        "test-transcript-list-facts"
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(Arc::clone(&self.0))
    }

    async fn apply(
        &self,
        context: cordis_plugin_sdk::PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(scan_facts_service(Arc::clone(input))))?;
        Ok(())
    }
}

/// 在进程上再挂一个插件，随进程一起卸载。
pub async fn mount<P: Plugin>(process: &mut Process, plugin: P, config: P::Config) {
    let fiber = process
        .root
        .plugin(plugin, config)
        .await
        .expect("the plugin starts");
    assert!(
        !matches!(fiber.state().state, cordis_plugin_sdk::FiberState::Failed),
        "the plugin must not fail while mounting: {:?}",
        fiber.state()
    );
    process.fibers.push(fiber);
}

/// 建一个工作目录为 `workspace` 的会话。
pub async fn create_session(process: &Process, session_id: &SessionId, workspace: &Path) {
    process
        .sessions()
        .api
        .create_session(CreateSessionParams {
            session_id: Some(session_id.clone()),
            cwd: Some(workspace.to_path_buf()),
            ..Default::default()
        })
        .await
        .expect("the session is created");
}

/// 追加一条消息。
pub async fn append(process: &Process, session_id: &SessionId, message: Message) {
    process
        .sessions()
        .api
        .append_message(session_id, message, None)
        .await
        .expect("the message is appended");
}

/// 跑一轮对话并等到结束。
pub async fn run_turn(process: &Process, session_id: &SessionId, prompt: &str) {
    run_turn_with_model(process, session_id, prompt, None).await;
}

/// 跑一轮并等到结束。model 显式声明模型身份时，Runtime 会把它写进回复消息的
/// modelId / providerId；未声明时与生产一致，由模型服务按会话解析。
pub async fn run_turn_with_model(
    process: &Process,
    session_id: &SessionId,
    prompt: &str,
    model: Option<agent_runtime_contracts::execution_and_scheduling::ModelRef>,
) {
    let runtime_service = process
        .root
        .service_snapshot::<AgentRuntimeService>()
        .expect("the agent runtime publishes its service");
    let mut options = AgentOptions::new("a".into(), "assistant");
    options.presenter.model = model;
    let receipt = runtime_service
        .api
        .run_agent(RunAgentRequest::new(
            session_id.clone(),
            Prompt::text(prompt),
            options,
        ))
        .await
        .expect("the run is accepted");
    let report = runtime_service
        .api
        .wait_submission(session_id, &receipt.submission_id)
        .await
        .expect("the run finishes");
    assert!(
        matches!(report.outcome, SubmissionOutcome::Executed(_)),
        "the run executes to the end: {report:?}"
    );
}

/// 模型请求里每条消息的简写：角色与正文（块按顺序拼接，`tool_use` 只留名字）。
pub fn labels(messages: &[AdapterMessage]) -> Vec<String> {
    messages
        .iter()
        .map(|message| {
            let role = match message.role {
                Role::User => "user",
                Role::Assistant => "assistant",
                role => return format!("{role:?}:"),
            };
            let content = match &message.content {
                MessageContent::Text(text) => text.clone(),
                MessageContent::Blocks(blocks) => blocks
                    .iter()
                    .map(|block| match block {
                        ContentBlock::Text { text, .. } => text.clone(),
                        ContentBlock::ToolUse { name, .. } => format!("[tool_use {name}]"),
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            ..
                        } => format!(
                            "[tool_result {tool_use_id} {}]",
                            content
                                .as_ref()
                                .map_or(String::new(), |content| match content {
                                    MessageContent::Text(text) => text.clone(),
                                    other => format!("{other:?}"),
                                })
                        ),
                        block => format!("[{block:?}]"),
                    })
                    .collect::<Vec<_>>()
                    .join(" "),
            };
            format!("{role}:{content}")
        })
        .collect()
}

/// 第一次模型请求里每条消息的简写，去掉日期附件（它的内容随当天变化）。
pub fn first_request_labels(calls: &AdapterCallLog) -> Vec<String> {
    let calls = calls.lock().unwrap();
    let request = calls.first().expect("the turn sends a model request");
    labels(&request.messages)
        .into_iter()
        .filter(|label| !label.contains("Today's date is"))
        .collect()
}

/// 请求里所有 user / assistant 文本中的 `<message-id>` 标签，按出现顺序。
pub fn request_message_ids(calls: &AdapterCallLog) -> Vec<String> {
    let calls = calls.lock().unwrap();
    let request = calls.first().expect("the turn sends a model request");
    let mut ids = Vec::new();
    for message in &request.messages {
        let texts = match &message.content {
            MessageContent::Text(text) => vec![text.clone()],
            MessageContent::Blocks(blocks) => blocks
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text, .. } => Some(text.clone()),
                    _ => None,
                })
                .collect(),
        };
        for text in texts {
            for tag in text.split("<message-id>").skip(1) {
                if let Some((id, _)) = tag.split_once("</message-id>") {
                    ids.push(id.to_owned());
                }
            }
        }
    }
    ids
}
