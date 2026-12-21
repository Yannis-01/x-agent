//! Real-prompt prefetch trigger and attachment consumption for memory-experience.

use std::{convert::Infallible, io, path::PathBuf, sync::Arc, time::Duration};

use agent_runtime_contracts::execution_and_scheduling::{InputOrigin, Prompt};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopPromptArgs, LoopPromptOutput, LoopPromptWaterfall,
};
use codeagent_plugin_memory_management::memory_experience::{
    ATTACHMENT_RELEVANT_EXPERIENCES, MemoryExperienceConfig, MemoryExperiencePlugin,
};
use codeagent_plugin_memory_management::memory_workspace::{
    MemoryWorkspace, MemoryWorkspaceConfig,
};
use context_management_contracts::context::context_attachments::{
    AttachmentCollectPayload, AttachmentCollectPhase,
};
use context_management_contracts::context::service::context_attachments::AttachmentCollectEvent;
use context_management_contracts::memory::MemoryWorkspaceService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::*;
use context_management_contracts::transcript::AppendReceipt;
use context_management_contracts::{BoxFuture, CancellationToken, QuerySource, SessionId};
use cordis_plugin_sdk::{CallbackError, Context, InjectSpec, Plugin, PluginRunContext, Runtime};
use core_contracts::ModelRef;

#[derive(Clone)]
struct FakeSession {
    cwd: PathBuf,
}

fn unsupported() -> SessionError {
    SessionError::Internal("fake session does not support this call".into())
}

impl SessionApi for FakeSession {
    fn create_session(
        &self,
        _: CreateSessionParams,
    ) -> BoxFuture<'_, Result<SessionHandle, SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }
    fn open_session<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<PathBuf>,
        _: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<SessionHandle, SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }
    fn get_cwd(&self, _: &SessionId) -> Result<PathBuf, SessionError> {
        Ok(self.cwd.clone())
    }
    fn change_cwd(&self, _: &SessionId, target: PathBuf) -> Result<PathBuf, SessionError> {
        Ok(target)
    }
    fn close_session<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<SessionCloseReason>,
    ) -> BoxFuture<'a, Result<CloseReport, SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }
    fn delete_session<'a>(&'a self, _: &'a SessionId) -> BoxFuture<'a, Result<(), SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }
    fn list_sessions(
        &self,
        _: ListSessionsParams,
    ) -> BoxFuture<'_, Result<Vec<SessionResponse>, SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }
    fn get_session<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionResponse, SessionError>> {
        let session_id = session_id.clone();
        Box::pin(async move {
            let parent_type = if session_id.as_str().starts_with("sub") {
                Some(ParentType::Parent)
            } else {
                Some(ParentType::Root)
            };
            Ok(SessionResponse {
                info: SessionInfo {
                    id: session_id,
                    directory: PathBuf::new(),
                    project_id: String::new(),
                    version: None,
                    time: SessionTime::default(),
                    parent_id: None,
                    parent_type,
                },
                title: None,
                tag: None,
                metadata: Default::default(),
                file_size: None,
                message_count: None,
            })
        })
    }
    fn agentic_session_search<'a>(
        &'a self,
        _: &'a str,
        _: &'a [SessionLogEntry],
        _: Option<CancellationToken>,
    ) -> BoxFuture<'a, Result<Vec<SessionLogEntry>, SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }
    fn check_cross_project_resume(
        &self,
        _: &SessionId,
        _: &std::path::Path,
    ) -> Result<CrossProjectResumeResult, SessionError> {
        Err(unsupported())
    }
    fn export_session<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ExportResponse, SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }
    fn get_session_messages(
        &self,
        _: &SessionId,
        _: Option<&MessageRevision>,
    ) -> Result<MessageView, SessionError> {
        Ok(MessageView {
            revision: MessageRevision {
                revision_id: "0".into(),
            },
            messages: Vec::new(),
        })
    }
    fn append_message<'a>(
        &'a self,
        _: &'a SessionId,
        _: Message,
        _: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, AppendMessageError>> {
        Box::pin(async { unimplemented!("append_message is not used") })
    }
    fn replace_message<'a>(
        &'a self,
        _: &'a SessionId,
        _: MessageRange,
        _: Vec<Message>,
        _: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, ReplaceMessageError>> {
        Box::pin(async { unimplemented!("replace_message is not used") })
    }
    fn insert_message<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<MessageId>,
        _: Vec<Message>,
        _: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, InsertMessageError>> {
        Box::pin(async { unimplemented!("insert_message is not used") })
    }
    fn delete_message<'a>(
        &'a self,
        _: &'a SessionId,
        _: MessageRange,
        _: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, DeleteMessageError>> {
        Box::pin(async { unimplemented!("delete_message is not used") })
    }
    fn rewind_message<'a>(
        &'a self,
        _: &'a SessionId,
        _: MessageId,
        _: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, RewindMessageError>> {
        Box::pin(async { unimplemented!("rewind_message is not used") })
    }
    fn reset_messages<'a>(
        &'a self,
        _: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionInfo, ResetMessagesError>> {
        Box::pin(async { unimplemented!("reset_messages is not used") })
    }
}

struct FakeSessionPlugin;
impl Plugin for FakeSessionPlugin {
    type Config = FakeSession;
    type Input = FakeSession;
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "test.fake.experience-session"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, context: PluginRunContext, input: &Self::Input) -> Result<(), io::Error> {
        context
            .provide(Arc::new(SessionService {
                api: Box::new(input.clone()),
            }))
            .map(|_| ())
            .map_err(io::Error::other)
    }
}

struct FakeWorkspacePlugin;
impl Plugin for FakeWorkspacePlugin {
    type Config = PathBuf;
    type Input = PathBuf;
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "test.fake.experience-workspace"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, context: PluginRunContext, input: &Self::Input) -> Result<(), io::Error> {
        let workspace = MemoryWorkspace::new(MemoryWorkspaceConfig {
            auto_memory_dir: Some(input.clone()),
            ..MemoryWorkspaceConfig::default()
        });
        context
            .provide(Arc::new(MemoryWorkspaceService::new(Box::new(workspace))))
            .map(|_| ())
            .map_err(io::Error::other)
    }
}

struct Harness {
    _runtime: Runtime,
    _temp: tempfile::TempDir,
    root: Context,
    memory_dir: PathBuf,
}

fn write_experience(memory_dir: &std::path::Path) {
    std::fs::create_dir_all(memory_dir).unwrap();
    std::fs::write(
        memory_dir.join("experience_rust_memory_leak.md"),
        "---\ntitle: Rust memory leak\ndescription: fix rust memory leak\ntype: experience\ncategory: debugging\nnature: pitfall\ntier: A\nqualityScore: 90\nkeywords: [rust, memory]\nproblemPatterns: [memory leak]\nupdated_at: \"2024-01-01T00:00:00Z\"\n---\n## 做法\nRestart the service after clearing the leak.\n## 关键信号\nERR_404 memory leak\n## 场景\nRust memory leak debugging\n## 证据或例子\nObserved with tests.\n",
    )
    .unwrap();
}

async fn mount() -> Harness {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let temp = tempfile::tempdir().unwrap();
    let memory_dir = temp.path().join("memory");
    write_experience(&memory_dir);
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    context
        .plugin(
            codeagent_plugin_fs::FileSystemPlugin,
            codeagent_plugin_fs::FileSystemConfig::new(temp.path()),
        )
        .await
        .unwrap();
    context
        .plugin(
            FakeSessionPlugin,
            FakeSession {
                cwd: project.clone(),
            },
        )
        .await
        .unwrap();
    context
        .plugin(FakeWorkspacePlugin, memory_dir.clone())
        .await
        .unwrap();
    context
        .plugin(
            MemoryExperiencePlugin,
            MemoryExperienceConfig {
                force_v2: Some(false),
                retrieval_delay_ms: Some(60_u64),
                ..MemoryExperienceConfig::default()
            },
        )
        .await
        .unwrap();
    Harness {
        _runtime: runtime,
        _temp: temp,
        root: context,
        memory_dir,
    }
}

async fn dispatch_prompt(root: &Context, session: &str, prompt: &str) {
    let args = LoopPromptArgs {
        session_id: SessionId::from(session),
        run_id: "run-1".into(),
        submission_id: "sub-1".into(),
        origin: InputOrigin::User,
        prompt: Prompt::text(prompt),
    };
    root.waterfall::<LoopPromptWaterfall, _, _>(args, |args| async move {
        Ok(LoopPromptOutput::Continue {
            prompt: args.prompt,
        })
    })
    .await
    .expect("prompt waterfall dispatches");
}

async fn collect_attachments(
    root: &Context,
    session: &str,
    source: &str,
    phase: AttachmentCollectPhase,
) -> Vec<AttachmentMessage> {
    let payload = AttachmentCollectPayload {
        session_id: SessionId::from(session),
        query_source: QuerySource(source.to_owned()),
        model: ModelRef {
            provider_id: Some("test".into()),
            model_id: "model".into(),
        },
        messages: Vec::new(),
        cancellation: CancellationToken::new(),
        phase,
        attachments: Vec::new(),
    };
    root.waterfall::<AttachmentCollectEvent, _, _>(payload, |payload| async move {
        Ok::<Vec<AttachmentMessage>, CallbackError>(payload.attachments)
    })
    .await
    .expect("attachment collect dispatches")
}

fn turn_start() -> AttachmentCollectPhase {
    AttachmentCollectPhase::TurnStart {
        turn_id: core_contracts::TurnId::from("turn-1"),
    }
}

fn user_prompt(text: &str) -> AttachmentCollectPhase {
    AttachmentCollectPhase::UserPromptSubmit {
        prompt: Prompt::text(text),
    }
}

async fn wait_for_relevant_experience(
    root: &Context,
    session: &str,
    source: &str,
) -> Vec<AttachmentMessage> {
    for _ in 0..200_u32 {
        let attachments = collect_attachments(root, session, source, turn_start()).await;
        if !attachments.is_empty() {
            return attachments;
        }
        tokio::time::sleep(Duration::from_millis(10_u64)).await;
    }
    Vec::new()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_prompt_starts_experience_prefetch_and_collect_chain_injects() {
    let harness = mount().await;
    dispatch_prompt(&harness.root, "main-1", "please fix rust memory leak error").await;
    let immediate = collect_attachments(&harness.root, "main-1", "main", user_prompt("")).await;
    assert!(
        immediate
            .iter()
            .all(|attachment| attachment.subtype != ATTACHMENT_RELEVANT_EXPERIENCES)
    );
    let attachments = wait_for_relevant_experience(&harness.root, "main-1", "main").await;
    let relevant: Vec<_> = attachments
        .iter()
        .filter(|attachment| attachment.subtype == ATTACHMENT_RELEVANT_EXPERIENCES)
        .collect();
    assert_eq!(relevant.len(), 1_usize);
    let content = relevant[0].content.as_str().unwrap();
    assert!(content.contains("[Relevant experience]"));
    assert!(content.contains("Restart the service"));
    assert!(harness.memory_dir.join("_experienceIndex.json").exists());
    let again = collect_attachments(&harness.root, "main-1", "main", turn_start()).await;
    assert!(
        again
            .iter()
            .all(|attachment| attachment.subtype != ATTACHMENT_RELEVANT_EXPERIENCES)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subagent_query_source_is_gated_out_from_real_prompt_prefetch() {
    let harness = mount().await;
    dispatch_prompt(&harness.root, "sub-1", "please fix rust memory leak error").await;
    let immediate = collect_attachments(&harness.root, "sub-1", "subagent", user_prompt("")).await;
    assert!(
        immediate
            .iter()
            .all(|attachment| attachment.subtype != ATTACHMENT_RELEVANT_EXPERIENCES)
    );
    let attachments = wait_for_relevant_experience(&harness.root, "sub-1", "subagent").await;
    assert!(
        attachments
            .iter()
            .all(|attachment| attachment.subtype != ATTACHMENT_RELEVANT_EXPERIENCES)
    );
    assert!(!harness.memory_dir.join("_experienceIndex.json").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attachment_prompt_fallback_starts_prefetch_when_prompt_waterfall_absent() {
    let harness = mount().await;
    collect_attachments(
        &harness.root,
        "main-2",
        "main",
        user_prompt("please fix rust memory leak error"),
    )
    .await;
    let attachments = wait_for_relevant_experience(&harness.root, "main-2", "main").await;
    assert!(
        attachments
            .iter()
            .any(|attachment| attachment.subtype == ATTACHMENT_RELEVANT_EXPERIENCES)
    );
}
