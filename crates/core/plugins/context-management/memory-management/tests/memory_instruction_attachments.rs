//! Base instruction discovery and attachment injection for AGENTS/CLAUDE/rules.

use std::{
    collections::{HashMap, HashSet},
    convert::Infallible,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use agent_runtime_contracts::execution_and_scheduling::Prompt;
use codeagent_plugin_memory_management::memory_global::{MemoryGlobalConfig, MemoryGlobalPlugin};
use codeagent_plugin_memory_management::memory_index::MemoryIndexPlugin;
use codeagent_plugin_memory_management::memory_stats::{MemoryStatsConfig, MemoryStatsPlugin};
use codeagent_plugin_memory_management::memory_workspace::{
    ATTACHMENT_GLOBAL_INSTRUCTIONS, ATTACHMENT_INSTRUCTIONS, InstructionAttachmentSerializer,
    MemorySettings, MemoryWorkspace, MemoryWorkspaceConfig, MemoryWorkspacePlugin,
};
use context_management_contracts::context::context_attachments::{
    AttachmentCollectPayload, AttachmentCollectPhase, AttachmentContext, AttachmentSectionHandle,
    AttachmentSerializeService, ContextAttachmentsApi, StaticAttachmentProvider,
};
use context_management_contracts::context::service::ContextAttachmentsService;
use context_management_contracts::context::service::context_attachments::AttachmentCollectEvent;
use context_management_contracts::session::service::{SessionClosedEvent, SessionService};
use context_management_contracts::session::session::{SessionCloseReason, SessionClosedPayload};
use context_management_contracts::session::*;
use context_management_contracts::transcript::AppendReceipt;
use context_management_contracts::{
    BoxFuture, CancellationToken, EventEnvelope, QuerySource, SessionId,
};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, Runtime};
use core_contracts::ModelRef;
use model_access_contracts::inference::{AdapterMessage, MessageContent};

const MANAGED_AGENTS: &str = "MANAGED_AGENTS_MARKER";
const MANAGED_LOCAL: &str = "MANAGED_LOCAL_MARKER";
const MANAGED_CLAUDE: &str = "MANAGED_CLAUDE_MARKER";
const MANAGED_RULE: &str = "MANAGED_RULE_MARKER";
const MANAGED_COMPAT_RULE: &str = "MANAGED_COMPAT_RULE_MARKER";
const USER_AGENTS: &str = "USER_AGENTS_MARKER";
const USER_LOCAL: &str = "USER_LOCAL_MARKER";
const USER_CLAUDE: &str = "USER_CLAUDE_MARKER";
const USER_RULE: &str = "USER_RULE_MARKER";
const USER_PERSISTENT: &str = "USER_PERSISTENT_MARKER";
const USER_CLAUDE_COMPAT: &str = "USER_CLAUDE_COMPAT_MARKER";
const USER_COMPAT_RULE: &str = "USER_COMPAT_RULE_MARKER";
const PROJECT_AGENTS: &str = "PROJECT_AGENTS_MARKER";
const PROJECT_LOCAL: &str = "PROJECT_LOCAL_MARKER";
const PROJECT_CLAUDE: &str = "PROJECT_CLAUDE_MARKER";
const PROJECT_CLAUDE_LOCAL: &str = "PROJECT_CLAUDE_LOCAL_MARKER";
const PROJECT_RULE: &str = "PROJECT_RULE_MARKER";
const PROJECT_PERSISTENT: &str = "PROJECT_PERSISTENT_MARKER";
const PROJECT_COMPAT_RULE: &str = "PROJECT_COMPAT_RULE_MARKER";
const PROJECT_CONDITIONAL: &str = "PROJECT_CONDITIONAL_MARKER";
const USER_CONDITIONAL: &str = "USER_CONDITIONAL_MARKER";
const MANAGED_CONDITIONAL: &str = "MANAGED_CONDITIONAL_MARKER";
const AUTO_MEMORY_TOPIC: &str = "AUTO_MEMORY_TOPIC_MARKER";

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn write_md(path: &Path, frontmatter: &str, body: &str) {
    write(path, &format!("---\n{frontmatter}\n---\n{body}\n"));
}

struct Fixture {
    root: tempfile::TempDir,
    home: PathBuf,
    managed: PathBuf,
    project: PathBuf,
    auto_mem: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let managed = root.path().join("managed");
        let project = root.path().join("project");
        let auto_mem = root.path().join("auto-memory");
        for directory in [&home, &managed, &project, &auto_mem] {
            fs::create_dir_all(directory).unwrap();
        }
        fs::create_dir_all(project.join(".git")).unwrap();
        Self {
            root,
            home,
            managed,
            project,
            auto_mem,
        }
    }

    fn config(&self) -> MemoryWorkspaceConfig {
        MemoryWorkspaceConfig {
            home_dir: Some(self.home.clone()),
            memory_base: Some(self.root.path().join("memory-base")),
            remote_memory_base: false,
            auto_memory_dir: Some(self.auto_mem.clone()),
            managed_dir: Some(self.managed.clone()),
            additional_directories: Vec::new(),
            additional_assets_dir: None,
            include_external: false,
            settings: MemorySettings::default(),
        }
    }

    fn seed(&self) {
        write(&self.managed.join("AGENTS.md"), MANAGED_AGENTS);
        write(&self.managed.join("AGENTS.local.md"), MANAGED_LOCAL);
        write_md(
            &self.managed.join("CLAUDE.md"),
            "type: user\ndescription: managed claude",
            &format!("<!-- hidden -->\n{MANAGED_CLAUDE}"),
        );
        write(&self.managed.join("rules/managed-rule.md"), MANAGED_RULE);
        write_md(
            &self.managed.join("rules/managed-conditional.md"),
            "type: project\nlayer: dynamic\npaths: [\"src/**\"]",
            MANAGED_CONDITIONAL,
        );
        write(
            &self.managed.join(".claude/rules/managed-compat.md"),
            MANAGED_COMPAT_RULE,
        );

        write(&self.home.join(".cac/AGENTS.md"), USER_AGENTS);
        write(&self.home.join(".cac/AGENTS.local.md"), USER_LOCAL);
        write(&self.home.join(".cac/CLAUDE.md"), USER_CLAUDE);
        write(&self.home.join(".cac/rules/unconditional.md"), USER_RULE);
        write_md(
            &self.home.join(".cac/rules/persistent.md"),
            "type: feedback\nlayer: persistent",
            USER_PERSISTENT,
        );
        write_md(
            &self.home.join(".cac/rules/conditional.md"),
            "type: project\nlayer: dynamic\npaths: [\"src/**\"]",
            USER_CONDITIONAL,
        );
        write(&self.home.join(".claude/CLAUDE.md"), USER_CLAUDE_COMPAT);
        write(
            &self.home.join(".claude/rules/compat-rule.md"),
            USER_COMPAT_RULE,
        );

        write(&self.project.join("AGENTS.md"), PROJECT_AGENTS);
        write(&self.project.join("AGENTS.local.md"), PROJECT_LOCAL);
        write(&self.project.join("CLAUDE.md"), PROJECT_CLAUDE);
        write(&self.project.join("CLAUDE.local.md"), PROJECT_CLAUDE_LOCAL);
        write(
            &self.project.join(".cac/rules/unconditional.md"),
            PROJECT_RULE,
        );
        write_md(
            &self.project.join(".cac/rules/persistent.md"),
            "type: project\nlayer: persistent\npaths: [\"src/**\"]",
            PROJECT_PERSISTENT,
        );
        write_md(
            &self.project.join(".cac/rules/conditional.md"),
            "type: project\nlayer: dynamic\npaths: [\"src/**\"]",
            PROJECT_CONDITIONAL,
        );
        write(
            &self.project.join(".claude/rules/compat-rule.md"),
            PROJECT_COMPAT_RULE,
        );
        write(&self.auto_mem.join("MEMORY.md"), "- [Topic](topic.md)");
        write(&self.auto_mem.join("topic.md"), AUTO_MEMORY_TOPIC);
    }
}

fn attachment_text(attachment: &AttachmentMessage) -> &str {
    attachment.content.as_str().unwrap_or_default()
}

fn visible_markers(attachments: &[AttachmentMessage]) -> Vec<&'static str> {
    let markers = [
        MANAGED_AGENTS,
        MANAGED_LOCAL,
        MANAGED_CLAUDE,
        MANAGED_RULE,
        MANAGED_COMPAT_RULE,
        MANAGED_CONDITIONAL,
        USER_AGENTS,
        USER_LOCAL,
        USER_CLAUDE,
        USER_RULE,
        USER_PERSISTENT,
        USER_CONDITIONAL,
        USER_CLAUDE_COMPAT,
        USER_COMPAT_RULE,
        PROJECT_AGENTS,
        PROJECT_LOCAL,
        PROJECT_CLAUDE,
        PROJECT_CLAUDE_LOCAL,
        PROJECT_RULE,
        PROJECT_PERSISTENT,
        PROJECT_CONDITIONAL,
        PROJECT_COMPAT_RULE,
        AUTO_MEMORY_TOPIC,
    ];
    markers
        .into_iter()
        .filter(|marker| {
            attachments
                .iter()
                .any(|attachment| attachment_text(attachment).contains(marker))
        })
        .collect()
}

#[test]
fn discovers_project_and_user_instruction_and_rule_files() {
    let fixture = Fixture::new();
    fixture.seed();
    let workspace = MemoryWorkspace::new(fixture.config());
    let directory = fixture.project.to_string_lossy().into_owned();
    let session = SessionId::from("session-discover");
    let attachments = workspace.collect_instruction_attachments(&session, &directory);

    assert_base_instruction_markers(&attachments);
    assert_instruction_attachment_shape(&attachments);
    assert_instruction_order_and_paths(&attachments);
}

fn assert_base_instruction_markers(attachments: &[AttachmentMessage]) {
    let markers = visible_markers(attachments);
    for expected in [
        MANAGED_AGENTS,
        MANAGED_LOCAL,
        MANAGED_CLAUDE,
        MANAGED_RULE,
        MANAGED_COMPAT_RULE,
        USER_AGENTS,
        USER_LOCAL,
        USER_CLAUDE,
        USER_RULE,
        USER_PERSISTENT,
        USER_CLAUDE_COMPAT,
        USER_COMPAT_RULE,
        PROJECT_AGENTS,
        PROJECT_LOCAL,
        PROJECT_CLAUDE,
        PROJECT_CLAUDE_LOCAL,
        PROJECT_RULE,
        PROJECT_PERSISTENT,
        PROJECT_COMPAT_RULE,
    ] {
        assert!(
            markers.contains(&expected),
            "missing instruction marker {expected}: {markers:?}"
        );
    }
    for excluded in [
        MANAGED_CONDITIONAL,
        USER_CONDITIONAL,
        PROJECT_CONDITIONAL,
        AUTO_MEMORY_TOPIC,
    ] {
        assert!(
            !markers.contains(&excluded),
            "unexpected base instruction marker {excluded}: {markers:?}"
        );
    }
}

fn assert_instruction_attachment_shape(attachments: &[AttachmentMessage]) {
    let managed_agents = attachments
        .iter()
        .find(|attachment| attachment_text(attachment).contains(MANAGED_AGENTS))
        .expect("managed agents attachment");
    let text = attachment_text(managed_agents);
    assert!(text.contains("AGENTS.md"));
    assert!(text.contains("Instructions from"));
    assert!(managed_agents.head.is_mute);
    assert_eq!(managed_agents.subtype, ATTACHMENT_INSTRUCTIONS);

    let managed_claude = attachments
        .iter()
        .find(|attachment| attachment_text(attachment).contains(MANAGED_CLAUDE))
        .expect("managed claude attachment");
    let claude_text = attachment_text(managed_claude);
    assert!(!claude_text.contains("description:"));
    assert!(!claude_text.contains("hidden"));
}

fn assert_instruction_order_and_paths(attachments: &[AttachmentMessage]) {
    let position = |marker: &str| {
        attachments
            .iter()
            .position(|attachment| attachment_text(attachment).contains(marker))
            .unwrap()
    };
    assert!(position(MANAGED_AGENTS) < position(USER_AGENTS));
    assert!(position(USER_AGENTS) < position(PROJECT_AGENTS));
    assert!(position(PROJECT_AGENTS) < position(PROJECT_LOCAL));
    assert!(position(PROJECT_AGENTS) < position(PROJECT_CLAUDE));
    assert!(position(PROJECT_CLAUDE) < position(PROJECT_CLAUDE_LOCAL));

    let mut paths: HashSet<String> = HashSet::new();
    for attachment in attachments {
        let text = attachment_text(attachment);
        let path_line = text
            .lines()
            .next()
            .unwrap_or_default()
            .strip_prefix("Instructions from ")
            .and_then(|rest| rest.strip_suffix(':'))
            .expect("source path header");
        assert!(
            paths.insert(path_line.to_owned()),
            "duplicate path {path_line}"
        );
    }
}

#[test]
fn dedupes_instruction_attachments_per_session_and_resets() {
    let fixture = Fixture::new();
    fixture.seed();
    let workspace = MemoryWorkspace::new(fixture.config());
    let directory = fixture.project.to_string_lossy().into_owned();
    let session = SessionId::from("session-discover");
    let attachments = workspace.collect_instruction_attachments(&session, &directory);
    assert!(!attachments.is_empty());
    assert!(
        workspace
            .collect_instruction_attachments(&session, &directory)
            .is_empty()
    );
    let other = SessionId::from("session-other");
    assert_eq!(
        workspace
            .collect_instruction_attachments(&other, &directory)
            .len(),
        attachments.len()
    );
    workspace.reset_session(&session);
    assert_eq!(
        workspace
            .collect_instruction_attachments(&session, &directory)
            .len(),
        attachments.len()
    );
}

#[test]
fn auto_memory_prompt_stays_intact() {
    let fixture = Fixture::new();
    fixture.seed();
    let workspace = MemoryWorkspace::new(fixture.config());
    let directory = fixture.project.to_string_lossy().into_owned();
    let prompt = workspace.build_prompt_for_directory(&directory);
    assert!(prompt.contains("# auto memory"));
    assert!(prompt.contains("## MEMORY.md"));
    assert!(prompt.contains("[Topic](topic.md)"));
}

#[test]
fn instruction_attachment_serializer_renders_text_for_model() {
    let serializer = InstructionAttachmentSerializer;
    let attachment = AttachmentMessage::text(ATTACHMENT_INSTRUCTIONS, "instructions body");
    let rendered = serializer.serialize_attachment(&attachment).unwrap();
    assert_eq!(
        rendered.content,
        MessageContent::Text("instructions body".to_owned())
    );
    let invalid = AttachmentMessage::new(ATTACHMENT_INSTRUCTIONS, serde_json::json!(7_u32));
    assert!(
        serializer.serialize_attachment(&invalid).is_err(),
        "non-text instruction attachment must not serialize"
    );
}

#[test]
fn claude_rules_conditional_injection_respects_layer() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    let home = root.path().join("home");
    fs::create_dir_all(project.join(".git")).unwrap();
    fs::create_dir_all(&home).unwrap();
    write_md(
        &project.join(".claude/rules/conditional.md"),
        "type: project\nlayer: dynamic\npaths: [\"src/**\"]",
        "CLAUDE_CONDITIONAL_BODY",
    );
    write_md(
        &project.join(".claude/rules/persistent.md"),
        "type: project\nlayer: persistent\npaths: [\"src/**\"]",
        "CLAUDE_PERSISTENT_BODY",
    );
    let config = MemoryWorkspaceConfig {
        home_dir: Some(home),
        ..MemoryWorkspaceConfig::default()
    };
    let workspace = MemoryWorkspace::new(config);
    let directory = project.to_string_lossy().into_owned();
    let session = SessionId::from("session-claude-rules");
    let matched =
        workspace.conditional_rule_attachments(&session, &directory, &["src/main.rs".to_owned()]);
    assert_eq!(matched.len(), 1_usize);
    assert_eq!(matched[0].content.as_str(), Some("CLAUDE_CONDITIONAL_BODY"));
    let base = workspace.collect_instruction_attachments(&session, &directory);
    assert!(
        base.iter()
            .any(|attachment| attachment_text(attachment).contains("CLAUDE_PERSISTENT_BODY"))
    );
    assert!(
        base.iter()
            .all(|attachment| !attachment_text(attachment).contains("CLAUDE_CONDITIONAL_BODY"))
    );
}

#[derive(Clone)]
struct FakeSession {
    cwds: Arc<Mutex<HashMap<String, PathBuf>>>,
}

impl FakeSession {
    fn new() -> Self {
        Self {
            cwds: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn set_cwd(&self, session: &str, directory: &Path) {
        self.cwds
            .lock()
            .unwrap()
            .insert(session.to_owned(), directory.to_path_buf());
    }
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
    fn get_cwd(&self, session_id: &SessionId) -> Result<PathBuf, SessionError> {
        self.cwds
            .lock()
            .unwrap()
            .get(session_id.as_str())
            .cloned()
            .ok_or(SessionError::NotFound)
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
            Ok(SessionResponse {
                info: SessionInfo {
                    id: session_id,
                    directory: PathBuf::new(),
                    project_id: String::new(),
                    version: None,
                    time: SessionTime::default(),
                    parent_id: None,
                    parent_type: Some(ParentType::Root),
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
        "test.fake.instruction-session"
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

#[derive(Clone)]
struct FakeAttachments {
    registered: Arc<Mutex<HashMap<String, Box<dyn AttachmentSerializeService>>>>,
    names: Arc<Mutex<Vec<String>>>,
}

impl FakeAttachments {
    fn new() -> Self {
        Self {
            registered: Arc::new(Mutex::new(HashMap::new())),
            names: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn serialize(&self, attachment: &AttachmentMessage) -> AdapterMessage {
        let guard = self.registered.lock().unwrap();
        guard
            .get(&attachment.subtype)
            .expect("serializer registered")
            .serialize_attachment(attachment)
            .unwrap()
    }
}

impl ContextAttachmentsApi for FakeAttachments {
    fn collect_attachments<'a>(
        &'a self,
        _payload: AttachmentCollectPayload,
    ) -> BoxFuture<'a, Result<Vec<AttachmentMessage>, SessionError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn static_attachments(
        &self,
        _context: &AttachmentContext,
    ) -> Result<Vec<AttachmentMessage>, SessionError> {
        Ok(Vec::new())
    }
    fn serialize_attachment(
        &self,
        _session_id: &SessionId,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        let guard = self.registered.lock().unwrap();
        let service = guard
            .get(&attachment.subtype)
            .ok_or_else(|| SessionError::InvalidInput("unregistered".into()))?;
        service.serialize_attachment(attachment)
    }
    fn register_attachment_serialize_service(
        &self,
        subtype: &str,
        service: Box<dyn AttachmentSerializeService>,
    ) -> Result<(), SessionError> {
        self.registered
            .lock()
            .unwrap()
            .insert(subtype.to_owned(), service);
        self.names.lock().unwrap().push(subtype.to_owned());
        Ok(())
    }
    fn register_static_section(
        &self,
        _name: &str,
        _get_attachment: Arc<StaticAttachmentProvider>,
    ) -> Result<AttachmentSectionHandle, SessionError> {
        Ok(AttachmentSectionHandle { id: 1_u64 })
    }
    fn unregister_static_section(
        &self,
        _handle: AttachmentSectionHandle,
    ) -> Result<(), SessionError> {
        Ok(())
    }
}

struct FakeAttachmentsPlugin;
impl Plugin for FakeAttachmentsPlugin {
    type Config = FakeAttachments;
    type Input = FakeAttachments;
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "test.fake.instruction-attachments"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, context: PluginRunContext, input: &Self::Input) -> Result<(), io::Error> {
        context
            .provide(Arc::new(ContextAttachmentsService {
                api: Box::new(input.clone()),
            }))
            .map(|_| ())
            .map_err(io::Error::other)
    }
}

struct Harness {
    _runtime: Runtime,
    root: Context,
    attachments: FakeAttachments,
    _temp: tempfile::TempDir,
}

async fn mount() -> Harness {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let temp = tempfile::tempdir().unwrap();
    let root_path = temp.path();
    let home = root_path.join("home");
    let managed = root_path.join("managed");
    let project_a = root_path.join("project-a");
    let project_b = root_path.join("project-b");
    for directory in [&home, &managed, &project_a, &project_b] {
        fs::create_dir_all(directory).unwrap();
    }
    fs::create_dir_all(project_a.join(".git")).unwrap();
    fs::create_dir_all(project_b.join(".git")).unwrap();
    write(&home.join(".cac/AGENTS.md"), USER_AGENTS);
    write(&home.join(".cac/CLAUDE.md"), USER_CLAUDE);
    write(&home.join(".cac/rules/user-rule.md"), USER_RULE);
    write(&home.join(".claude/CLAUDE.md"), USER_CLAUDE_COMPAT);
    write(&managed.join("AGENTS.md"), MANAGED_AGENTS);
    write(&managed.join("rules/managed-rule.md"), MANAGED_RULE);
    write(&project_a.join("AGENTS.md"), PROJECT_AGENTS);
    write(&project_a.join("AGENTS.local.md"), PROJECT_LOCAL);
    write(&project_a.join("CLAUDE.md"), PROJECT_CLAUDE);
    write(&project_a.join(".cac/rules/rule.md"), PROJECT_RULE);
    write(
        &project_a.join(".claude/rules/compat.md"),
        PROJECT_COMPAT_RULE,
    );
    write(&project_b.join("AGENTS.md"), "PROJECT_B_ONLY_MARKER");

    context
        .plugin(
            codeagent_plugin_fs::FileSystemPlugin,
            codeagent_plugin_fs::FileSystemConfig::new(root_path),
        )
        .await
        .unwrap();
    context.plugin(MemoryIndexPlugin, ()).await.unwrap();
    context
        .plugin(MemoryStatsPlugin, MemoryStatsConfig::default())
        .await
        .unwrap();
    let session = FakeSession::new();
    session.set_cwd("session-a", &project_a);
    session.set_cwd("session-a-sub", &project_a);
    session.set_cwd("session-b", &project_b);
    context.plugin(FakeSessionPlugin, session).await.unwrap();
    let attachments = FakeAttachments::new();
    context
        .plugin(FakeAttachmentsPlugin, attachments.clone())
        .await
        .unwrap();
    context
        .plugin(
            MemoryGlobalPlugin,
            MemoryGlobalConfig {
                home_dir: Some(home.clone()),
                memory_base: Some(home.join(".cac")),
                managed_dir: Some(managed),
                include_external: false,
                user_settings_enabled: true,
            },
        )
        .await
        .unwrap();
    context.plugin(MemoryWorkspacePlugin, ()).await.unwrap();
    Harness {
        _runtime: runtime,
        root: context,
        attachments,
        _temp: temp,
    }
}

fn prompt_phase() -> AttachmentCollectPhase {
    AttachmentCollectPhase::UserPromptSubmit {
        prompt: Prompt::text("hello"),
    }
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
            model_id: "model-x".into(),
        },
        messages: Vec::new(),
        cancellation: CancellationToken::new(),
        phase,
        attachments: Vec::new(),
    };
    root.waterfall::<AttachmentCollectEvent, _, _>(payload, |payload| async move {
        Ok::<Vec<AttachmentMessage>, cordis_plugin_sdk::CallbackError>(payload.attachments)
    })
    .await
    .expect("attachment waterfall dispatches")
}

fn instruction_attachments(attachments: &[AttachmentMessage]) -> Vec<&AttachmentMessage> {
    attachments
        .iter()
        .filter(|attachment| {
            matches!(
                attachment.subtype.as_str(),
                ATTACHMENT_INSTRUCTIONS | ATTACHMENT_GLOBAL_INSTRUCTIONS
            )
        })
        .collect()
}

#[tokio::test]
async fn plugin_collects_global_and_project_instruction_attachments_once() {
    let harness = mount().await;
    let names = harness.attachments.names.lock().unwrap().clone();
    assert!(names.iter().any(|name| name == ATTACHMENT_INSTRUCTIONS));
    assert!(
        names
            .iter()
            .any(|name| name == ATTACHMENT_GLOBAL_INSTRUCTIONS)
    );

    let subagent =
        collect_attachments(&harness.root, "session-a", "subagent", prompt_phase()).await;
    assert!(instruction_attachments(&subagent).is_empty());

    let first = collect_attachments(&harness.root, "session-a", "main", prompt_phase()).await;
    let injected = instruction_attachments(&first);
    assert_plugin_markers_and_serialization(&harness, &injected);

    let second = collect_attachments(&harness.root, "session-a", "main", prompt_phase()).await;
    assert!(instruction_attachments(&second).is_empty());
    assert_session_isolation(&harness).await;
    assert_session_close_reinjects(&harness).await;
}

fn assert_plugin_markers_and_serialization(harness: &Harness, injected: &[&AttachmentMessage]) {
    let cloned: Vec<AttachmentMessage> = injected.iter().map(|item| (*item).clone()).collect();
    let markers = visible_markers(&cloned);
    for expected in [
        MANAGED_AGENTS,
        MANAGED_RULE,
        USER_AGENTS,
        USER_CLAUDE,
        USER_RULE,
        USER_CLAUDE_COMPAT,
        PROJECT_AGENTS,
        PROJECT_LOCAL,
        PROJECT_CLAUDE,
        PROJECT_RULE,
        PROJECT_COMPAT_RULE,
    ] {
        assert!(
            markers.contains(&expected),
            "missing plugin instruction marker {expected}: {markers:?}"
        );
    }
    let global = injected
        .iter()
        .find(|attachment| attachment.subtype == ATTACHMENT_GLOBAL_INSTRUCTIONS)
        .expect("global instruction attachment");
    assert_eq!(global.subtype, ATTACHMENT_GLOBAL_INSTRUCTIONS);
    let project = injected
        .iter()
        .find(|attachment| attachment_text(attachment).contains(PROJECT_AGENTS))
        .expect("project instruction attachment");
    assert_eq!(project.subtype, ATTACHMENT_INSTRUCTIONS);
    assert_eq!(
        project.part_kind,
        Some(context_management_contracts::transcript::PartKind::Text)
    );
    for attachment in injected {
        let rendered = harness.attachments.serialize(attachment);
        assert_eq!(
            rendered.content,
            MessageContent::Text(attachment_text(attachment).to_owned())
        );
        assert!(matches!(
            Message::Attachment((*attachment).clone()),
            Message::Attachment(_)
        ));
    }
}

async fn assert_session_isolation(harness: &Harness) {
    let project_b = collect_attachments(&harness.root, "session-b", "main", prompt_phase()).await;
    let project_b_injected = instruction_attachments(&project_b);
    assert!(
        project_b_injected
            .iter()
            .any(|attachment| attachment_text(attachment).contains("PROJECT_B_ONLY_MARKER"))
    );
    assert!(
        project_b_injected
            .iter()
            .all(|attachment| !attachment_text(attachment).contains(PROJECT_AGENTS))
    );
    assert!(
        project_b_injected
            .iter()
            .any(|attachment| attachment_text(attachment).contains(USER_AGENTS))
    );
}

async fn assert_session_close_reinjects(harness: &Harness) {
    let closed = EventEnvelope::new(
        "00000000-0000-7000-8000-000000000000",
        "test",
        "1970-01-01T00:00:00.000Z",
        SessionClosedPayload {
            cwd: None,
            reason: SessionCloseReason::UserRequest,
            parent_session_id: None,
            parent_type: None,
        },
    )
    .with_session_id("session-a");
    harness
        .root
        .emit::<SessionClosedEvent>(closed)
        .expect("session closed event dispatches");
    let reset = collect_attachments(&harness.root, "session-a", "main", prompt_phase()).await;
    assert!(
        instruction_attachments(&reset)
            .iter()
            .any(|attachment| attachment_text(attachment).contains(PROJECT_AGENTS))
    );
}
