//! 扩展上下文插件的生命周期：挂载后，每次请求的静态附件里出现技能与命令目录。
//!
//! 把附件服务、来源（斜杠注册表或两个目录）和本插件一起挂进同一个运行时，再通过
//! `ContextAttachmentsApi::static_attachments` 收集一次——验证的是端到端联调，
//! 而不是本插件自己的渲染函数。
//!
//! 附件服务用一个最小的测试替身发布：它只实现本插件用到的三个入口（登记
//! 序列化服务、登记/注销静态段、收集静态附件）。真实的 `ContextAttachments`
//! 需要会话服务与运行上下文，而技能列表的注入不读写会话，替身足以验证
//! 本插件的注册行为与每次请求的求值结果。

use codeagent_plugin_command_management::{CommandConfig, CommandPlugin};
use codeagent_plugin_extension_context::{ExtensionContextPlugin, SECTION_NAME};
use codeagent_plugin_skill_management::{SkillConfig, SkillPlugin};
use context_management_contracts::context::context_attachments::{
    Attachment, AttachmentContext, AttachmentSerializeService, AttachmentType, CollectType,
    ContextAttachmentsApi, SessionWriteError, StaticAttachmentProvider,
};
use context_management_contracts::context::service::context_attachments::ContextAttachmentsService;
use context_management_contracts::session::Message;
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime, ServiceVisibility};
use core_contracts::{ModelRef, SessionId};
use std::path::Path;
use std::sync::{Arc, Mutex};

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
    serializers: Vec<(AttachmentType, Arc<dyn AttachmentSerializeService>)>,
    sections: Vec<(u64, String, Arc<StaticAttachmentProvider>)>,
}

/// 只实现本插件用到的入口的附件服务。`attachment_message` 按登记的序列化服务
/// 分发，因此能验证本插件登记的序列化服务确实被用到。
struct FakeAttachments(Arc<Mutex<FakeState>>);

impl ContextAttachmentsApi for FakeAttachments {
    fn static_attachments(&self, context: &AttachmentContext) -> Vec<Attachment> {
        let sections = Self::locked(&self.0).sections.clone();
        sections
            .into_iter()
            .flat_map(|(_, _, get)| get(context))
            .collect()
    }

    fn attachment_message(&self, attachment: &Attachment) -> Result<Message, SessionWriteError> {
        let serializer = Self::locked(&self.0)
            .serializers
            .iter()
            .find(|(registered, _)| *registered == attachment.r#type)
            .map(|(_, serializer)| Arc::clone(serializer))
            .ok_or(SessionWriteError::SerializationFailed {
                attachment_type: attachment.r#type,
            })?;
        serializer
            .serialize_attachment(attachment)
            .map_err(|error| match error {
                context_management_contracts::session::SessionError::NotFound => {
                    SessionWriteError::SessionNotFound
                }
                other => SessionWriteError::Internal(format!("{other:?}")),
            })
    }

    fn register_attachment_serialize_service(
        &self,
        attachment_type: AttachmentType,
        serializer: Box<dyn AttachmentSerializeService>,
    ) -> Result<(), context_management_contracts::session::SessionError> {
        let mut state = Self::locked(&self.0);
        if state
            .serializers
            .iter()
            .any(|(registered, _)| *registered == attachment_type)
        {
            return Err(
                context_management_contracts::session::SessionError::InvalidInput(
                    "already registered".into(),
                ),
            );
        }
        state
            .serializers
            .push((attachment_type, Arc::from(serializer)));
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

/// 挂载附件服务 → 两个目录 → MCP 服务替身 → 本插件。MCP 服务与本插件的真实
/// 挂载顺序相同：先有 MCP 服务，扩展上下文插件再激活。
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
    if with_skills {
        root.plugin(SkillPlugin, SkillConfig::new(skills.path(), project.path()))
            .await
            .unwrap();
    }
    if with_commands {
        root.plugin(
            CommandPlugin,
            CommandConfig::new(commands.path(), project.path()),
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
fn attachment_context(context_window: u64) -> AttachmentContext {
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

/// 本次请求里，本插件贡献的技能列表文本；没有贡献时为 `None`。
fn listing(attachments: &FakeAttachments) -> Option<String> {
    let texts: Vec<String> = attachments
        .static_attachments(&request_context())
        .into_iter()
        .filter(|attachment| attachment.r#type == AttachmentType::SkillListing)
        .filter_map(|attachment| attachment.content.downcast_ref::<String>().cloned())
        .collect();
    assert!(
        texts.len() <= 1,
        "at most one skill listing per request, got {texts:?}"
    );
    texts.into_iter().next()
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
async fn the_listing_serialises_into_one_user_side_text_message() {
    // The registered serializer decides the message shape. It must produce a
    // single user-role message whose one block is plain text: the model layer
    // forwards text, tool calls and two kernel system blocks to the model and
    // rejects an attachment block before the request is sent, which leaves the
    // conversation waiting without an error.
    let f = fixture(true, true).await;
    let attachments = f.attachments();
    let produced = attachments
        .static_attachments(&request_context())
        .into_iter()
        .find(|attachment| attachment.r#type == AttachmentType::SkillListing)
        .expect("a listing is produced");
    let message = attachments
        .attachment_message(&produced)
        .expect("SkillListing has a registered serializer");
    assert_eq!(
        message.role,
        context_management_contracts::session::MessageRole::User
    );
    assert_eq!(
        message.kind,
        context_management_contracts::session::MessageKind::Attachment
    );
    let [context_management_contracts::session::MessageBlock::Text(content)] = &message.content[..]
    else {
        panic!("expected exactly one text block, got {:?}", message.content);
    };
    // The whole listing travels as the text, header included.
    assert!(content.starts_with("可用扩展"), "{content}");
    assert!(
        content.contains("`/safe-edit`: Edit with care"),
        "{content}"
    );
}

#[tokio::test]
async fn the_section_is_registered_under_its_own_name() {
    let f = fixture(true, true).await;
    let attachments = f.attachments();
    assert_eq!(attachments.section_names(), vec![SECTION_NAME]);
    // The service rejects a second section under a taken name, which proves
    // ours is registered.
    let again = attachments
        .register_static_section(SECTION_NAME, Arc::new(|_: &AttachmentContext| Vec::new()));
    assert!(again.is_err(), "our section must already own the name");
}

#[tokio::test]
async fn the_serializer_is_registered_for_skill_listings() {
    // Any serializer will do here: the point is only that the type is taken.
    struct Passthrough;
    impl AttachmentSerializeService for Passthrough {
        fn serialize_attachment(
            &self,
            _attachment: &Attachment,
        ) -> Result<Message, context_management_contracts::session::SessionError> {
            unreachable!("the registration is refused before this is ever called")
        }
    }

    let f = fixture(true, true).await;
    let attachments = f.attachments();
    // A second registration of the same type is refused: ours is already there.
    assert!(
        attachments
            .register_attachment_serialize_service(
                AttachmentType::SkillListing,
                Box::new(Passthrough),
            )
            .is_err()
    );
    // Other types stay unregistered, so the plugin does not claim more than it uses.
    let other = Attachment {
        r#type: AttachmentType::File,
        content: Arc::new("x".to_owned()),
    };
    assert!(attachments.attachment_message(&other).is_err());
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
async fn connected_mcp_servers_are_listed_after_the_extensions() {
    let (f, _state) = fixture_with(
        true,
        true,
        vec![summary("filesystem", 16), summary("time", 3)],
    )
    .await;

    let text = listing(&f.attachments()).expect("the listing is attached");
    assert!(text.contains("`/safe-edit`: Edit with care"), "{text}");
    assert!(text.contains("已连接的 MCP 服务器"), "{text}");
    assert!(text.contains("- `filesystem`：16 个工具"), "{text}");
    assert!(text.contains("- `time`：3 个工具"), "{text}");
    // MCP 清单在扩展清单之后，两者之间空一行。
    let extensions = text.find("可用扩展").unwrap();
    let mcp = text.find("已连接的 MCP 服务器").unwrap();
    assert!(extensions < mcp, "{text}");
}

#[tokio::test]
async fn the_mcp_listing_follows_the_service_without_remounting() {
    let (f, state) = fixture_with(true, true, vec![summary("filesystem", 16)]).await;
    let text = listing(&f.attachments()).unwrap();
    assert!(text.contains("- `filesystem`：16 个工具"), "{text}");

    state.lock().unwrap().clear();
    let text = listing(&f.attachments()).unwrap();
    assert!(
        !text.contains("MCP"),
        "a disconnected server is no longer listed: {text}"
    );
    assert!(
        text.contains("`/safe-edit`"),
        "extensions are still listed: {text}"
    );
}

#[tokio::test]
async fn mcp_servers_are_listed_even_without_extensions() {
    let (f, _state) = fixture_with(false, false, vec![summary("time", 3)]).await;

    let text = listing(&f.attachments()).expect("the MCP listing is attached on its own");
    assert!(text.contains("已连接的 MCP 服务器"), "{text}");
    assert!(!text.contains("可用扩展"), "{text}");
}

#[tokio::test]
async fn a_missing_mcp_service_leaves_the_listing_unchanged() {
    let f = fixture(true, true).await;
    let text = listing(&f.attachments()).unwrap();
    assert!(!text.contains("MCP"), "{text}");
    assert!(text.contains("`/safe-edit`: Edit with care"), "{text}");
}
