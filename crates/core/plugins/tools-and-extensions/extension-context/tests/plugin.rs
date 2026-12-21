//! 扩展上下文插件的生命周期：挂载后，每次请求的静态附件里出现技能与命令目录。
//!
//! 把附件服务、来源（斜杠注册表或两个目录）和本插件一起挂进同一个运行时，再通过
//! `ContextAttachmentsApi::static_attachments` 收集一次——验证的是端到端联调，
//! 而不是本插件自己的渲染函数。
//!
//! 附件服务用一个最小的测试替身发布：它只实现本插件用到的入口（登记/注销静态段、收集静态
//! 附件），接口必需的动态附件收集入口固定返回空列表。真实的 `ContextAttachments` 需要会话服务
//! 与运行上下文，而技能列表的注入不读写会话，替身足以验证本插件的注册行为与每次请求的求值
//! 结果。

use agent_runtime_contracts::execution_and_scheduling::AgentContext;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    AgentDisposedEvent, AgentLifecycle, AgentLoopStart, AgentLoopStartEvent, EventEnvelope,
};
use codeagent_plugin_extension_context::{
    AGENT_SECTION_NAME, DEFINITION_SECTION_NAME, ExtensionContextPlugin, MCP_SECTION_NAME,
    SECTION_NAME,
};
use codeagent_plugin_skill_management::{CommandConfig, SkillConfig, SkillPlugin};
use codeagent_plugin_subagent_management::{AgentCatalog, SubagentConfig};
use context_management_contracts::BoxFuture;
use context_management_contracts::context::context_attachments::{
    AttachmentCollectPayload, AttachmentContext, AttachmentSerializeService, ContextAttachmentsApi,
    StaticAttachmentProvider, attachment_subtype,
};
use context_management_contracts::context::service::context_attachments::ContextAttachmentsService;
use context_management_contracts::session::{AttachmentMessage, AttachmentMessageExt, PartKind};
use cordis_plugin_sdk::Event as _;
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{
    DispatchMode, EventRouting, InjectSpec, Plugin, PluginRunContext, Runtime, ServiceVisibility,
};
use core_contracts::structured_model::AdapterMessage;
use core_contracts::{ModelRef, SessionId};
use std::path::Path;
use std::sync::{Arc, Mutex};
use subagent_management_contracts::{
    AgentCatalogError, AgentConfig, AgentDefinition, AgentProvider, AgentSource,
    SubagentCatalogService,
};

fn write_skill(root: &Path, name: &str, description: &str) {
    std::fs::create_dir_all(root.join(name)).unwrap();
    std::fs::write(
        root.join(name).join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\n---\nBody.\n"),
    )
    .unwrap();
}

fn write_command(root: &Path, relative: &str, description: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        format!("---\ndescription: {description}\n---\nBody.\n"),
    )
    .unwrap();
}

// ---- 附件服务的测试替身 ----

#[derive(Default)]
struct FakeState {
    sections: Vec<(u64, String, Arc<StaticAttachmentProvider>)>,
    /// 已登记的序列化服务：提供方类型 → 服务。
    serializers: std::collections::HashMap<String, Box<dyn AttachmentSerializeService>>,
}

/// 只实现本插件用到的入口的附件服务；接口必需的动态附件收集入口固定返回空列表。
struct FakeAttachments(Arc<Mutex<FakeState>>);

impl FakeAttachments {
    /// 已登记序列化服务的提供方类型。
    fn serializer_subtypes(&self) -> Vec<String> {
        Self::locked(&self.0).serializers.keys().cloned().collect()
    }
}

impl ContextAttachmentsApi for FakeAttachments {
    /// 本插件不收集动态附件；接口要求实现这一入口，这里固定返回空列表。
    fn collect_attachments<'a>(
        &'a self,
        _: AttachmentCollectPayload,
    ) -> BoxFuture<
        'a,
        Result<Vec<AttachmentMessage>, context_management_contracts::session::SessionError>,
    > {
        Box::pin(async move { Ok(Vec::new()) })
    }

    /// 按登记顺序求值各静态段；求值失败的段不贡献附件，与真实的附件服务一致。
    fn static_attachments(
        &self,
        context: &AttachmentContext,
    ) -> Result<Vec<AttachmentMessage>, context_management_contracts::session::SessionError> {
        let sections = Self::locked(&self.0).sections.clone();
        Ok(sections
            .into_iter()
            .flat_map(|(_, _, get)| get(context).unwrap_or_default())
            .collect())
    }

    /// 把附件消息转成模型消息：与真实的附件服务一致，按提供方类型查已登记的序列化服务。
    fn serialize_attachment(
        &self,
        _session_id: &SessionId,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, context_management_contracts::session::SessionError> {
        use context_management_contracts::session::SessionError;
        Self::locked(&self.0)
            .serializers
            .get(&attachment.subtype)
            .ok_or_else(|| {
                SessionError::InvalidInput(format!(
                    "no serializer registered for attachment subtype {:?}",
                    attachment.subtype
                ))
            })?
            .serialize_attachment(attachment)
    }

    fn register_attachment_serialize_service(
        &self,
        subtype: &str,
        service: Box<dyn AttachmentSerializeService>,
    ) -> Result<(), context_management_contracts::session::SessionError> {
        use context_management_contracts::session::SessionError;
        let mut state = Self::locked(&self.0);
        if state.serializers.contains_key(subtype) {
            return Err(SessionError::InvalidInput("already registered".into()));
        }
        state.serializers.insert(subtype.to_owned(), service);
        Ok(())
    }

    fn register_static_section(
        &self,
        name: &str,
        get_attachment: Arc<StaticAttachmentProvider>,
    ) -> Result<
        context_management_contracts::context::context_attachments::AttachmentSectionHandle,
        context_management_contracts::session::SessionError,
    > {
        use context_management_contracts::session::SessionError;
        let name = name.trim();
        if name.is_empty() {
            return Err(SessionError::InvalidInput("empty name".into()));
        }
        let mut state = Self::locked(&self.0);
        let id = state.sections.len() as u64 + 1;
        if state
            .sections
            .iter()
            .any(|(_, registered, _)| registered == name)
        {
            return Err(SessionError::InvalidInput("duplicate name".into()));
        }
        state.sections.push((id, name.to_owned(), get_attachment));
        Ok(
            context_management_contracts::context::context_attachments::AttachmentSectionHandle {
                id,
            },
        )
    }

    fn unregister_static_section(
        &self,
        handle: context_management_contracts::context::context_attachments::AttachmentSectionHandle,
    ) -> Result<(), context_management_contracts::session::SessionError> {
        Self::locked(&self.0)
            .sections
            .retain(|(id, _, _)| *id != handle.id);
        Ok(())
    }
}

impl FakeAttachments {
    fn locked(state: &Arc<Mutex<FakeState>>) -> std::sync::MutexGuard<'_, FakeState> {
        state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn section_names(&self) -> Vec<String> {
        Self::locked(&self.0)
            .sections
            .iter()
            .map(|(_, name, _)| name.clone())
            .collect()
    }
}

/// 把附件服务替身发布为 `ContextAttachmentsService` 的插件。
struct FakeAttachmentsPlugin(Arc<Mutex<FakeState>>);

impl Plugin for FakeAttachmentsPlugin {
    type Config = ();
    type Input = Arc<Mutex<FakeState>>;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.context.attachments"
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(Arc::clone(&self.0))
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        state: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context
            .provide(Arc::new(ContextAttachmentsService {
                api: Box::new(FakeAttachments(Arc::clone(state))),
            }))
            .map_err(|error| std::io::Error::other(format!("{error:?}")))?;
        Ok(())
    }
}

// ---- 夹具 ----

/// 一个正在运行、目录完全隔离的运行时。运行时必须比服务引用活得久。
struct Fixture {
    state: Arc<Mutex<FakeState>>,
    _runtime: Arc<Runtime>,
    _skills: tempfile::TempDir,
    _commands: tempfile::TempDir,
    _project: tempfile::TempDir,
}

/// 技能插件的配置：`with_commands` 时再带上命令目录，两个目录由同一个插件发布。
fn skill_config(
    skills: &Path,
    commands: &Path,
    project: &Path,
    with_commands: bool,
) -> SkillConfig {
    let config = SkillConfig::new(skills, project);
    if with_commands {
        config.with_commands(CommandConfig::new(commands, project))
    } else {
        config
    }
}

/// 挂载附件服务 → 目录（技能目录，以及可选的命令目录）→ MCP 服务替身 → 本插件。
/// MCP 服务与本插件的真实挂载顺序相同：先有 MCP 服务，扩展上下文插件再激活。
///
/// 命令目录由技能插件在同一个插件里发布，所以带命令目录时挂载的也是技能
/// 插件，配置上多一份命令目录。
async fn fixture_with(
    with_commands: bool,
    with_skills: bool,
    mcp: Vec<mcp_contracts::McpServerSummary>,
) -> (Fixture, Summaries) {
    let skills = tempfile::TempDir::new().unwrap();
    let commands = tempfile::TempDir::new().unwrap();
    let project = tempfile::TempDir::new().unwrap();
    write_skill(skills.path(), "safe-edit", "Edit with care");
    write_skill(skills.path(), "review", "Review a change");
    if with_commands {
        write_command(commands.path(), "deploy.md", "Ship the workspace");
        write_command(commands.path(), "team/fix.md", "Fix an issue");
    }

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let state = Arc::new(Mutex::new(FakeState::default()));
    root.plugin(FakeAttachmentsPlugin(Arc::clone(&state)), ())
        .await
        .unwrap();
    if with_skills || with_commands {
        root.plugin(
            SkillPlugin,
            skill_config(
                skills.path(),
                commands.path(),
                project.path(),
                with_commands,
            ),
        )
        .await
        .unwrap();
    }
    let mcp = Arc::new(Mutex::new(mcp));
    root.plugin(FakeMcpPlugin(Arc::clone(&mcp)), ())
        .await
        .unwrap();
    root.plugin(ExtensionContextPlugin, ()).await.unwrap();
    (
        Fixture {
            state,
            _runtime: Arc::new(runtime),
            _skills: skills,
            _commands: commands,
            _project: project,
        },
        mcp,
    )
}

/// 挂载附件服务 → 两个目录 → 本插件。
async fn fixture(with_commands: bool, with_skills: bool) -> Fixture {
    fixture_with(with_commands, with_skills, Vec::new()).await.0
}

impl Fixture {
    fn attachments(&self) -> FakeAttachments {
        FakeAttachments(Arc::clone(&self.state))
    }
}

fn request_context() -> AttachmentContext {
    attachment_context(200_000)
}

/// 一个与真实模型相当的上下文窗口。
// `collect_type` 是契约里暂时保留的弃用字段，构造时仍然必须填写。
#[allow(deprecated)]
fn attachment_context(context_window: u64) -> AttachmentContext {
    use context_management_contracts::context::context_attachments::CollectType;
    AttachmentContext {
        session_id: SessionId::from("extension-context-test"),
        collect_type: CollectType::TurnStart,
        messages: Vec::new(),
        context_window,
        model: ModelRef {
            provider_id: Some("test".into()),
            model_id: "test-model".into(),
        },
    }
}

/// 本次请求里，本插件贡献的全部清单附件。三类清单各自独立成段，所以一次请求
/// 最多有三条，按技能与命令、MCP 服务器、子代理的顺序排列。
fn listing_attachments(attachments: &FakeAttachments) -> Vec<AttachmentMessage> {
    attachments
        .static_attachments(&request_context())
        .expect("the static sections are assembled")
        .into_iter()
        .filter(|attachment| attachment.subtype == attachment_subtype::SKILL_LISTING)
        .collect()
}

/// 本次请求里，开头与 `header` 一致的那一条清单附件；没有时为 `None`。
fn section_attachment(attachments: &FakeAttachments, header: &str) -> Option<AttachmentMessage> {
    listing_attachments(attachments)
        .into_iter()
        .find(|attachment| {
            attachment
                .content
                .as_str()
                .is_some_and(|text| text.starts_with(header))
        })
}

/// 本次请求里，开头与 `header` 一致的那一条清单的文本；没有或不是纯文本时为 `None`。
fn section(attachments: &FakeAttachments, header: &str) -> Option<String> {
    Some(
        section_attachment(attachments, header)?
            .content
            .as_str()?
            .to_owned(),
    )
}

/// 技能与命令清单开头的文字，用来在附件中认出这一段。
const EXTENSION_HEADER: &str = "可用扩展（技能与命令）";

/// MCP 服务器清单开头的文字，用来在附件中认出这一段。
const MCP_HEADER: &str = "已连接的 MCP 服务器";

/// 子代理清单开头的文字，用来在附件中认出这一段。
const AGENT_HEADER: &str = "可用子代理";

/// 本次请求里，本插件贡献的技能与命令清单附件；没有贡献时为 `None`。
fn listing_attachment(attachments: &FakeAttachments) -> Option<AttachmentMessage> {
    section_attachment(attachments, EXTENSION_HEADER)
}

/// 本次请求里，本插件贡献的技能与命令清单文本；没有贡献或清单不是纯文本时为 `None`。
fn listing(attachments: &FakeAttachments) -> Option<String> {
    section(attachments, EXTENSION_HEADER)
}

// ---- 测试 ----

#[tokio::test]
async fn each_request_carries_the_skills_and_commands_as_a_static_attachment() {
    let f = fixture(true, true).await;
    let text = listing(&f.attachments()).expect("the listing is attached to every request");
    assert!(text.contains("可用扩展"), "{text}");
    assert!(text.contains("`/safe-edit`: Edit with care"), "{text}");
    assert!(text.contains("`/review`: Review a change"), "{text}");
    assert!(text.contains("`/deploy`: Ship the workspace"), "{text}");
    assert!(text.contains("`/team:fix`: Fix an issue"), "{text}");
    // Sorted by name so the listing is stable across requests.
    let review = text.find("`/review`").unwrap();
    let safe = text.find("`/safe-edit`").unwrap();
    assert!(review < safe, "{text}");
    // By default only names and descriptions travel: the model loads a body
    // through the Skill tool when it uses an asset, so a request does not
    // carry every body.
    assert!(!text.contains("正文："), "{text}");
    assert!(!text.contains("Body."), "{text}");
    assert!(
        text.contains("请调用 Skill 工具加载它"),
        "the listing tells the model how to load an asset: {text}"
    );
}

#[tokio::test]
async fn without_a_command_catalogue_only_skills_are_listed() {
    let f = fixture(false, true).await;
    let text = listing(&f.attachments()).unwrap();
    assert!(text.contains("`/safe-edit`"), "{text}");
    assert!(!text.contains("team:fix"), "{text}");
}

#[tokio::test]
async fn nothing_is_attached_when_no_extension_is_available() {
    // An empty attachment would add a blank user-side message to every request,
    // so the section contributes nothing instead.
    let f = fixture(false, false).await;
    assert!(
        listing(&f.attachments()).is_none(),
        "no listing must be attached when there is nothing to list"
    );
}

#[tokio::test]
async fn the_listing_follows_the_catalogue_without_remounting() {
    let f = fixture(true, true).await;
    let skills = f
        ._runtime
        .context()
        .reflect()
        .get::<skill_command_contracts::SkillCatalogService>(ServiceVisibility::Published)
        .unwrap()
        .expect("the skill catalogue is published");
    assert!(listing(&f.attachments()).unwrap().contains("`/safe-edit`"));

    skills.set_enabled("safe-edit", false).unwrap();
    // The section is evaluated on every request and rescans the catalogue.
    assert!(
        !listing(&f.attachments()).unwrap().contains("`/safe-edit`"),
        "a disabled skill must drop out of the next request"
    );
}

#[tokio::test]
async fn the_listing_is_plain_text_sent_to_the_model_as_one_user_side_text_message() {
    // The plugin registers a serializer that turns the listing into a single
    // user-side text message. The model layer forwards text, tool calls and two
    // kernel system blocks to the model and rejects any other block before the
    // request is sent, which leaves the conversation waiting without an error,
    // so the listing must be plain text and nothing else.
    let f = fixture(true, true).await;
    let attachments = f.attachments();
    assert_eq!(
        attachments.serializer_subtypes(),
        vec![attachment_subtype::SKILL_LISTING.to_owned()],
        "the plugin registers a serializer for its own attachment"
    );
    let produced = listing_attachment(&attachments).expect("a listing is produced");
    assert_eq!(produced.subtype, attachment_subtype::SKILL_LISTING);
    assert_eq!(
        produced.part_kind,
        Some(PartKind::Text),
        "the listing shows as a text part"
    );
    let content = produced
        .content
        .as_str()
        .expect("the listing is plain text");
    // The whole listing travels as the text, header included.
    assert!(content.starts_with("可用扩展"), "{content}");
    assert!(
        content.contains("`/safe-edit`: Edit with care"),
        "{content}"
    );
    let model = attachments
        .serialize_attachment(
            &SessionId::from("session"),
            &AttachmentMessage {
                part_kind: produced.part_kind,
                ..AttachmentMessage::new(produced.subtype.clone(), produced.content.clone())
            },
        )
        .expect("the registered serializer sends the listing to the model");
    assert!(matches!(
        model.role,
        core_contracts::structured_model::Role::User
    ));
    assert!(matches!(
        model.content,
        core_contracts::structured_model::MessageContent::Text(text) if text == content
    ));
}

#[tokio::test]
async fn a_second_serializer_registration_for_skill_listings_is_refused() {
    // The plugin's own registration owns the type: a later registration of the
    // same type is refused before its service can ever be called.
    struct Never;
    impl AttachmentSerializeService for Never {
        fn serialize_attachment(
            &self,
            _: &AttachmentMessage,
        ) -> Result<AdapterMessage, context_management_contracts::session::SessionError> {
            unreachable!("the registration is refused before this is ever called")
        }
    }

    let f = fixture(true, true).await;
    assert!(
        f.attachments()
            .register_attachment_serialize_service(
                attachment_subtype::SKILL_LISTING,
                Box::new(Never),
            )
            .is_err()
    );
}

#[tokio::test]
async fn each_listing_owns_its_own_section() {
    let f = fixture(true, true).await;
    let attachments = f.attachments();
    // The definition of the running agent comes first; the three listings follow in a
    // fixed order, each in its own section.
    assert_eq!(
        attachments.section_names(),
        vec![
            DEFINITION_SECTION_NAME,
            SECTION_NAME,
            MCP_SECTION_NAME,
            AGENT_SECTION_NAME
        ]
    );
    // The service rejects a second section under a taken name, which proves
    // each of ours is registered.
    for name in [SECTION_NAME, MCP_SECTION_NAME, AGENT_SECTION_NAME] {
        let again = attachments
            .register_static_section(name, Arc::new(|_: &AttachmentContext| Ok(Vec::new())));
        assert!(again.is_err(), "our section must already own {name}");
    }
}

#[tokio::test]
async fn a_failed_registration_removes_the_sections_registered_before_it() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let state = Arc::new(Mutex::new(FakeState::default()));
    root.plugin(FakeAttachmentsPlugin(Arc::clone(&state)), ())
        .await
        .unwrap();

    // Take the name of the last section, so the plugin registers its first two
    // sections and then fails on the third.
    let attachments = FakeAttachments(Arc::clone(&state));
    attachments
        .register_static_section(
            AGENT_SECTION_NAME,
            Arc::new(|_: &AttachmentContext| Ok(Vec::new())),
        )
        .unwrap();

    // The plugin fails to activate and reports the duplicate name.
    let activated = root.plugin(ExtensionContextPlugin, ()).await;
    assert!(activated.is_err(), "a taken section name fails activation");

    // The sections it had registered are gone. Only the occupant is left, so a
    // later instance of the plugin can register all of its sections.
    assert_eq!(
        attachments.section_names(),
        vec![AGENT_SECTION_NAME.to_owned()]
    );
}

/// 只用于向注册表登记命令的处理器；本测试不执行命令。
struct Noop;

impl skill_command_contracts::SlashCommandHandler for Noop {
    fn execute<'a>(
        &'a self,
        _raw_args: &'a str,
        _context: &'a skill_command_contracts::SlashCommandContext<'a>,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<
                        skill_command_contracts::SlashCommandResult,
                        skill_command_contracts::SlashCommandError,
                    >,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            Ok(skill_command_contracts::SlashCommandResult::Text(
                String::new(),
            ))
        })
    }
}

#[tokio::test]
async fn with_a_registry_the_listing_follows_what_is_actually_registered() {
    // A skill and a command may share a name, but the registry keeps one
    // handler per name. The listing must describe that handler, not merge both
    // catalogues and describe an asset that would never run.
    let user = tempfile::TempDir::new().unwrap();
    let project = tempfile::TempDir::new().unwrap();
    write_skill(user.path(), "deploy", "the SKILL description");
    write_skill(user.path(), "only-skill", "a skill with no command");

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let state = Arc::new(Mutex::new(FakeState::default()));
    root.plugin(FakeAttachmentsPlugin(Arc::clone(&state)), ())
        .await
        .unwrap();
    root.plugin(codeagent_plugin_slash_command::SlashCommandPlugin, ())
        .await
        .unwrap();
    let registry = root
        .reflect()
        .get::<skill_command_contracts::SlashCommandRegistryService>(ServiceVisibility::Published)
        .unwrap()
        .expect("the registry is published");
    // The command wins the name `deploy` by being registered first.
    let _command = registry
        .register("deploy", "the COMMAND description", &[], Arc::new(Noop))
        .unwrap();
    root.plugin(SkillPlugin, SkillConfig::new(user.path(), project.path()))
        .await
        .unwrap();
    root.plugin(ExtensionContextPlugin, ()).await.unwrap();

    let text = listing(&FakeAttachments(state)).unwrap();
    assert!(
        text.contains("`/deploy`: the COMMAND description"),
        "the listing must describe the command that actually runs:\n{text}"
    );
    assert!(
        !text.contains("the SKILL description"),
        "the shadowed skill must not be advertised:\n{text}"
    );
    assert!(
        text.contains("`/only-skill`: a skill with no command"),
        "{text}"
    );
}

// ---- MCP 服务器清单 ----

type Summaries = Arc<Mutex<Vec<mcp_contracts::McpServerSummary>>>;

/// MCP 服务的替身。只实现同步读取的摘要；清单不调用其余方法，它们返回“未提供”。
struct FakeMcp(Summaries);

fn unsupported<T>() -> mcp_contracts::McpFuture<'static, T> {
    Box::pin(async {
        Err(mcp_contracts::McpError::Unsupported(
            "not needed".to_owned(),
        ))
    })
}

impl mcp_contracts::McpBackend for FakeMcp {
    fn connected_servers(&self) -> Vec<mcp_contracts::McpServerSummary> {
        self.0.lock().unwrap().clone()
    }

    fn servers(&self) -> mcp_contracts::McpFuture<'_, Vec<mcp_contracts::McpServerStatus>> {
        unsupported()
    }

    fn add(
        &self,
        _request: mcp_contracts::McpAddRequest,
    ) -> mcp_contracts::McpFuture<'_, mcp_contracts::McpAddOutcome> {
        unsupported()
    }

    fn remove(
        &self,
        _name: &str,
        _scope: Option<mcp_contracts::McpScope>,
    ) -> mcp_contracts::McpFuture<'_, mcp_contracts::McpRemovedServer> {
        unsupported()
    }

    fn connect(&self, _name: &str) -> mcp_contracts::McpFuture<'_, mcp_contracts::McpServerStatus> {
        unsupported()
    }

    fn disconnect(
        &self,
        _name: &str,
    ) -> mcp_contracts::McpFuture<'_, mcp_contracts::McpServerStatus> {
        unsupported()
    }

    fn disconnect_all(&self) -> mcp_contracts::McpFuture<'_, usize> {
        unsupported()
    }

    fn tools(&self) -> mcp_contracts::McpFuture<'_, Vec<mcp_contracts::McpToolInfo>> {
        unsupported()
    }

    fn call_tool(
        &self,
        _server: &str,
        _tool: &str,
        _arguments: serde_json::Value,
    ) -> mcp_contracts::McpFuture<'_, mcp_contracts::McpToolResult> {
        unsupported()
    }

    fn elicitations(&self) -> mcp_contracts::McpFuture<'_, Vec<mcp_contracts::McpElicitation>> {
        unsupported()
    }

    fn reply_elicitation(
        &self,
        _server: &str,
        _elicitation_id: Option<&str>,
        _action: mcp_contracts::ElicitationAction,
        _content: Option<serde_json::Value>,
    ) -> mcp_contracts::McpFuture<'_, ()> {
        unsupported()
    }
}

/// 把 MCP 服务替身发布为 `McpService` 的插件。
struct FakeMcpPlugin(Summaries);

impl Plugin for FakeMcpPlugin {
    type Config = ();
    type Input = Summaries;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.mcp"
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(Arc::clone(&self.0))
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        state: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let backend: Arc<dyn mcp_contracts::McpBackend> = Arc::new(FakeMcp(Arc::clone(state)));
        context
            .provide(Arc::new(mcp_contracts::McpService::from_arc(backend)))
            .map(|_| ())
            .map_err(|error| std::io::Error::other(format!("{error:?}")))
    }
}

fn summary(name: &str, tool_count: usize) -> mcp_contracts::McpServerSummary {
    mcp_contracts::McpServerSummary {
        name: name.to_owned(),
        tool_count,
    }
}

/// MCP 服务替身在本插件之前挂载，与真实装配的顺序一致：宿主先挂载 MCP 插件，
/// 再挂载扩展上下文插件。
#[tokio::test]
async fn connected_mcp_servers_are_listed_apart_from_the_extensions() {
    let (f, _state) = fixture_with(
        true,
        true,
        vec![summary("filesystem", 16), summary("time", 3)],
    )
    .await;

    let attachments = f.attachments();
    let text = listing(&attachments).expect("the extension listing is attached");
    assert!(text.contains("`/safe-edit`: Edit with care"), "{text}");
    let mcp = section(&attachments, MCP_HEADER).expect("the MCP listing is attached");
    assert!(mcp.contains("- `filesystem`：16 个工具"), "{mcp}");
    assert!(mcp.contains("- `time`：3 个工具"), "{mcp}");
    // The two listings are separate attachments. Skills stay in theirs: a skill's
    // description may mention MCP, so the check looks for the MCP heading.
    assert!(!text.contains(MCP_HEADER), "{text}");
    assert!(!mcp.contains("可用扩展"), "{mcp}");
}

#[tokio::test]
async fn the_mcp_listing_follows_the_service_without_remounting() {
    let (f, state) = fixture_with(true, true, vec![summary("filesystem", 16)]).await;
    let mcp = section(&f.attachments(), MCP_HEADER).unwrap();
    assert!(mcp.contains("- `filesystem`：16 个工具"), "{mcp}");

    state.lock().unwrap().clear();
    let attachments = f.attachments();
    assert!(
        section(&attachments, MCP_HEADER).is_none(),
        "a disconnected server leaves no MCP listing"
    );
    let text = listing(&attachments).unwrap();
    assert!(
        text.contains("`/safe-edit`"),
        "extensions are still listed: {text}"
    );
}

#[tokio::test]
async fn mcp_servers_are_listed_even_without_extensions() {
    let (f, _state) = fixture_with(false, false, vec![summary("time", 3)]).await;

    let attachments = f.attachments();
    let mcp = section(&attachments, MCP_HEADER).expect("the MCP listing is attached on its own");
    assert!(mcp.contains("- `time`：3 个工具"), "{mcp}");
    assert!(
        listing(&attachments).is_none(),
        "no extension listing without extensions"
    );
}

#[tokio::test]
async fn a_missing_mcp_service_leaves_the_listing_unchanged() {
    let f = fixture(true, true).await;
    let attachments = f.attachments();
    assert!(
        section(&attachments, MCP_HEADER).is_none(),
        "no MCP listing without an MCP service"
    );
    let text = listing(&attachments).unwrap();
    assert!(text.contains("`/safe-edit`: Edit with care"), "{text}");
}

// ---- 子代理清单 ----

fn write_agent(root: &Path, name: &str, description: &str) {
    std::fs::create_dir_all(root).unwrap();
    std::fs::write(
        root.join(format!("{name}.md")),
        format!("---\nname: {name}\ndescription: {description}\n---\nYou review code.\n"),
    )
    .unwrap();
}

/// 把一个真实的子代理目录发布为 `SubagentCatalogService` 的插件。
struct SubagentCataloguePlugin(SubagentCatalogService);

impl Plugin for SubagentCataloguePlugin {
    type Config = ();
    type Input = SubagentCatalogService;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.subagent.catalogue"
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(self.0.clone())
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        catalogue: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context
            .provide(Arc::new(catalogue.clone()))
            .map(|_| ())
            .map_err(|error| std::io::Error::other(format!("{error:?}")))
    }
}

/// 插件管理登记来源时走的就是 `AgentProvider`；这里用一个最小的实现模拟
/// 一个启用的插件携带的子代理。
struct PluginSource(Vec<AgentDefinition>);

impl AgentProvider for PluginSource {
    fn list(&self) -> Result<Vec<AgentDefinition>, AgentCatalogError> {
        Ok(self.0.clone())
    }

    fn get(&self, name: &str) -> Result<AgentDefinition, AgentCatalogError> {
        self.0
            .iter()
            .find(|agent| agent.name == name)
            .cloned()
            .ok_or_else(|| AgentCatalogError::NotFound(name.to_owned()))
    }

    fn source(&self) -> AgentSource {
        AgentSource::Plugin
    }
}

/// 挂载附件服务 → 两个目录（可选）→ 子代理目录 → 本插件。子代理目录与本插件的
/// 真实挂载顺序相同：先有目录，扩展上下文插件再激活。
async fn fixture_with_agents(
    with_extensions: bool,
    agents: &Path,
) -> (Fixture, SubagentCatalogService) {
    let skills = tempfile::TempDir::new().unwrap();
    let commands = tempfile::TempDir::new().unwrap();
    let project = tempfile::TempDir::new().unwrap();
    write_skill(skills.path(), "safe-edit", "Edit with care");
    write_command(commands.path(), "deploy.md", "Ship the workspace");

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let state = Arc::new(Mutex::new(FakeState::default()));
    root.plugin(FakeAttachmentsPlugin(Arc::clone(&state)), ())
        .await
        .unwrap();
    if with_extensions {
        // 技能目录和命令目录由同一个技能插件发布。
        root.plugin(
            SkillPlugin,
            skill_config(skills.path(), commands.path(), project.path(), true),
        )
        .await
        .unwrap();
    }
    let catalogue = SubagentCatalogService::new(AgentCatalog::load(&SubagentConfig::new(
        agents,
        project.path(),
    )));
    root.plugin(SubagentCataloguePlugin(catalogue.clone()), ())
        .await
        .unwrap();
    root.plugin(ExtensionContextPlugin, ()).await.unwrap();
    (
        Fixture {
            state,
            _runtime: Arc::new(runtime),
            _skills: skills,
            _commands: commands,
            _project: project,
        },
        catalogue,
    )
}

#[tokio::test]
async fn subagents_are_listed_apart_from_the_extensions() {
    let user = tempfile::TempDir::new().unwrap();
    let agents = user.path().join("agents");
    write_agent(&agents, "reviewer", "Reviews a change.");
    let (f, _catalogue) = fixture_with_agents(true, &agents).await;

    let attachments = f.attachments();
    let text = listing(&attachments).expect("the extension listing is attached");
    assert!(text.contains("`/safe-edit`: Edit with care"), "{text}");
    let subagents = section(&attachments, AGENT_HEADER).expect("the subagent listing is attached");
    assert!(
        subagents.contains("- `reviewer`: Reviews a change.\n"),
        "{subagents}"
    );
    // 内置的子代理也在清单里，名称原样保留。
    assert!(subagents.contains("- `general-purpose`: "), "{subagents}");
    // 两份清单是各自独立的附件，内容不混在一起。
    assert!(!text.contains("可用子代理"), "{text}");
    assert!(!subagents.contains("可用扩展"), "{subagents}");
}

#[tokio::test]
async fn subagents_are_listed_even_without_extensions() {
    let user = tempfile::TempDir::new().unwrap();
    let (f, _catalogue) = fixture_with_agents(false, &user.path().join("agents")).await;

    let attachments = f.attachments();
    let subagents =
        section(&attachments, AGENT_HEADER).expect("the subagent listing is attached on its own");
    assert!(subagents.starts_with(AGENT_HEADER), "{subagents}");
    assert!(
        listing(&attachments).is_none(),
        "no extension listing without extensions"
    );
}

#[tokio::test]
async fn the_subagent_listing_follows_the_catalogue_without_remounting() {
    let user = tempfile::TempDir::new().unwrap();
    let agents = user.path().join("agents");
    let (f, catalogue) = fixture_with_agents(true, &agents).await;
    let subagent_listing = || section(&f.attachments(), AGENT_HEADER).unwrap();
    let first = subagent_listing();
    assert!(!first.contains("`reviewer`"), "{first}");

    // 新建的定义文件在下一轮请求里出现。
    write_agent(&agents, "reviewer", "Reviews a change.");
    let second = subagent_listing();
    assert!(
        second.contains("- `reviewer`: Reviews a change.\n"),
        "{second}"
    );

    // 插件携带的子代理：插件管理把它登记为目录的一个来源，登记存在期间它出现在清单里。
    let registration = catalogue.register_provider(Arc::new(PluginSource(vec![AgentDefinition {
        name: "team-market:team-reviewer".to_owned(),
        description: "Reviews changes for the team.".to_owned(),
        source: AgentSource::Plugin,
        path: String::new(),
        system_prompt: "You review code.".to_owned(),
        config: AgentConfig::default(),
    }])));
    let third = subagent_listing();
    assert!(
        third.contains("- `team-market:team-reviewer`: Reviews changes for the team.\n"),
        "{third}"
    );
    // 插件停用或卸载时登记被丢弃，它的子代理随之消失；其余内容不受影响。
    drop(registration);
    let fourth = subagent_listing();
    assert!(!fourth.contains("`team-market:team-reviewer`"), "{fourth}");
    assert!(fourth.contains("`reviewer`"), "{fourth}");
    let extensions = listing(&f.attachments()).unwrap();
    assert!(
        extensions.contains("`/safe-edit`"),
        "the extension listing is on its own: {extensions}"
    );
}

#[tokio::test]
async fn a_missing_subagent_catalogue_leaves_the_listing_unchanged() {
    let f = fixture(true, true).await;
    let attachments = f.attachments();
    assert!(
        section(&attachments, AGENT_HEADER).is_none(),
        "no subagent listing without a catalogue"
    );
    let text = listing(&attachments).unwrap();
    assert!(text.contains("`/safe-edit`: Edit with care"), "{text}");
}

// ---- 代理定义：系统提示与预先载入的技能 ----

/// 代理定义那一段的开头。
const ROLE_HEADER: &str = "你这次的身份和工作方式";

/// 运行时在一次循环开始时发出的实例配置：代理类型、系统提示，以及定义要求预先
/// 载入的技能。
fn agent_context(session: &str, agent_type: &str, skills: &[&str]) -> AgentContext {
    serde_json::from_value(serde_json::json!({
        "identity": {
            "runtime_id": "runtime",
            "session_id": session,
            "agent_instance_id": "instance",
        },
        "generation": 1,
        "agent_id": "agent",
        "parent_agent_id": "agent",
        "agent_name": "name",
        "agent_type": agent_type,
        "system_prompt": "You review changes carefully.",
        "presenter": { "skills": skills },
    }))
    .unwrap()
}

/// 像运行时一样，发出一次“循环即将开始”的通知。
async fn loop_starts(runtime: &Runtime, agent_context: &AgentContext) {
    let session = agent_context.identity.session_id.clone();
    let envelope = EventEnvelope::new(
        "event-1".to_owned(),
        AgentLoopStartEvent::NAME,
        "2026-12-15T00:00:00.000Z".to_owned(),
        AgentLoopStart {
            session_id: session.clone(),
            submission_id: serde_json::from_value(serde_json::json!("submission-1")).unwrap(),
            agent_context: agent_context.clone(),
        },
    )
    .with_session_id(session.to_string());
    runtime
        .context()
        .with_event_routing(EventRouting::Broadcast)
        .events()
        .dispatch::<AgentLoopStartEvent>(DispatchMode::Parallel, envelope)
        .unwrap()
        .collect()
        .await
        .unwrap();
}

/// 像运行时一样，发出一次“代理实例已关闭”的通知。
async fn agent_disposed(runtime: &Runtime, session: &str) {
    let lifecycle: AgentLifecycle = serde_json::from_value(serde_json::json!({
        "identity": {
            "runtime_id": "runtime",
            "session_id": session,
            "agent_instance_id": "instance",
        },
        "agent_state": {
            "status": "Idle",
            "loop_status": "Idle",
            "agent_status": "Disposed",
        },
        "run_id": null,
        "agent_kind": null,
    }))
    .unwrap();
    let envelope = EventEnvelope::new(
        "event-2".to_owned(),
        AgentDisposedEvent::NAME,
        "2026-12-15T00:00:01.000Z".to_owned(),
        lifecycle,
    )
    .with_session_id(session.to_owned());
    runtime
        .context()
        .with_event_routing(EventRouting::Broadcast)
        .events()
        .dispatch::<AgentDisposedEvent>(DispatchMode::Parallel, envelope)
        .unwrap()
        .collect()
        .await
        .unwrap();
}

/// 这个会话本次请求里的代理定义那一段；没有时为 `None`。
fn definition(attachments: &FakeAttachments, session: &str) -> Option<String> {
    // `collect_type` 是契约里暂时保留的弃用字段，构造时仍然必须填写。
    #[allow(deprecated)]
    let context = AttachmentContext {
        session_id: SessionId::from(session),
        collect_type:
            context_management_contracts::context::context_attachments::CollectType::TurnStart,
        messages: Vec::new(),
        context_window: 200_000,
        model: ModelRef {
            provider_id: Some("test".into()),
            model_id: "test-model".into(),
        },
    };
    attachments
        .static_attachments(&context)
        .expect("the static sections are assembled")
        .into_iter()
        .filter(|attachment| attachment.subtype == attachment_subtype::SKILL_LISTING)
        .map(|attachment| attachment.content.as_str().unwrap_or_default().to_owned())
        .find(|text| text.starts_with(ROLE_HEADER))
}

#[tokio::test]
async fn the_definition_of_the_running_agent_is_injected_into_its_own_session() {
    let user = tempfile::TempDir::new().unwrap();
    let (f, _catalogue) = fixture_with_agents(true, &user.path().join("agents")).await;
    let session = "extension-context-test";
    let attachments = f.attachments();

    // 代理开始之前，没有代理定义那一段。
    assert!(definition(&attachments, session).is_none());
    let before = listing_attachments(&attachments).len();

    // 定义要求预先载入一个存在的技能和一个不存在的技能。
    let context = agent_context(session, "reviewer", &["safe-edit", "missing-skill"]);
    loop_starts(&f._runtime, &context).await;

    let first_definition = definition(&attachments, session).expect("the definition is attached");
    assert!(
        first_definition.contains("You review changes carefully."),
        "{first_definition}"
    );
    assert!(
        first_definition.contains("### safe-edit\nBody.\n"),
        "the body of the declared skill is preloaded: {first_definition}"
    );
    assert!(
        !first_definition.contains("missing-skill"),
        "a skill that does not exist is ignored: {first_definition}"
    );
    // 代理定义那一段排在本插件其余各段之前。
    assert_eq!(listing_attachments(&attachments).len(), before + 1);
    let first = listing_attachments(&attachments)
        .first()
        .expect("the definition comes first")
        .content
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(first.starts_with(ROLE_HEADER), "{first}");
    // 技能与命令清单、子代理清单照常产出，内容不与代理定义混在一起。
    assert!(
        listing(&attachments).is_some(),
        "the extension listing stays"
    );
    assert!(
        section(&attachments, AGENT_HEADER).is_some(),
        "the subagent listing stays"
    );

    // 同一个实例再次运行：技能不重复载入。
    loop_starts(&f._runtime, &context).await;
    let again = definition(&attachments, session).expect("the definition stays");
    assert_eq!(again.matches("### safe-edit").count(), 1, "{again}");

    // 其他会话看不到这个代理的定义。
    assert!(definition(&attachments, "another-session").is_none());

    // 代理实例关闭之后，记录被清除。
    agent_disposed(&f._runtime, session).await;
    assert!(definition(&attachments, session).is_none());
    assert_eq!(listing_attachments(&attachments).len(), before);
}

#[tokio::test]
async fn a_main_session_without_a_definition_gets_nothing_injected() {
    let f = fixture(true, true).await;
    let session = "extension-context-test";

    // 普通的主会话没有代理类型；它的系统提示不是来自定义，不注入。
    loop_starts(&f._runtime, &agent_context(session, "", &[])).await;
    assert!(definition(&f.attachments(), session).is_none());
}
