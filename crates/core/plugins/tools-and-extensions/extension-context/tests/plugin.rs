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
use codeagent_plugin_extension_context::{
    Entry, ExtensionContextConfig, ExtensionContextPlugin, MAX_BODY_CHARS, MAX_TOTAL_BODY_CHARS,
    SECTION_NAME, render_with_bodies,
};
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

/// 挂载附件服务 → 两个目录 → 本插件，使用默认配置。
async fn fixture(with_commands: bool, with_skills: bool) -> Fixture {
    fixture_with(
        with_commands,
        with_skills,
        ExtensionContextConfig::default(),
    )
    .await
}

/// 挂载附件服务 → 两个目录 → 本插件，使用给定的配置。
async fn fixture_with(
    with_commands: bool,
    with_skills: bool,
    config: ExtensionContextConfig,
) -> Fixture {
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
    root.plugin(ExtensionContextPlugin, config).await.unwrap();
    Fixture {
        state,
        _runtime: Arc::new(runtime),
        _skills: skills,
        _commands: commands,
        _project: project,
    }
}

impl Fixture {
    fn attachments(&self) -> FakeAttachments {
        FakeAttachments(Arc::clone(&self.state))
    }
}

fn request_context() -> AttachmentContext {
    AttachmentContext {
        session_id: SessionId::from("extension-context-test"),
        collect_type: CollectType::TurnStart,
        messages: Vec::new(),
        context_window: 0,
        model: ModelRef {
            provider_id: "test".into(),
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
async fn bodies_are_listed_only_when_the_plugin_is_configured_to_include_them() {
    // The fallback for a model that cannot call the Skill tool: every body is
    // put into the listing, so the model can follow an asset without a tool.
    let f = fixture_with(
        true,
        true,
        ExtensionContextConfig {
            include_bodies: true,
        },
    )
    .await;
    let text = listing(&f.attachments()).expect("the listing is attached to every request");
    assert!(text.contains("`/deploy`: Ship the workspace"), "{text}");
    assert_eq!(text.matches("正文：").count(), 4, "{text}");
    assert_eq!(text.matches("  Body.\n").count(), 4, "{text}");
}

#[test]
fn bodies_are_cut_or_left_out_when_they_would_grow_the_listing_without_bound() {
    let entry = |name: &str| Entry {
        name: name.to_owned(),
        description: format!("{name} description"),
    };
    // A body longer than the per-entry limit is cut and marked as such.
    let long = "x".repeat(MAX_BODY_CHARS + 25);
    let text = render_with_bodies(&[(entry("long"), Some(long))]);
    assert!(text.contains("（正文过长，已截断）"), "{text}");
    assert_eq!(text.matches('x').count(), MAX_BODY_CHARS, "{text}");

    // Bodies are added in order until the total limit is used up; the rest are
    // listed by name only and marked as left out.
    let full = "y".repeat(MAX_BODY_CHARS);
    let entries: Vec<(Entry, Option<String>)> = (0..6)
        .map(|index| (entry(&format!("e{index}")), Some(full.clone())))
        .collect();
    let text = render_with_bodies(&entries);
    let included = MAX_TOTAL_BODY_CHARS / MAX_BODY_CHARS;
    assert_eq!(text.matches("正文：").count(), 6, "{text}");
    assert_eq!(
        text.matches("（正文过长，未纳入上下文）").count(),
        6 - included,
        "{text}"
    );
    assert_eq!(text.matches('y').count(), MAX_TOTAL_BODY_CHARS, "{text}");

    // An asset whose body cannot be read is listed, and the gap is visible.
    let text = render_with_bodies(&[(entry("gone"), None)]);
    assert!(text.contains("（正文不可用）"), "{text}");

    // Without assets there is no listing at all.
    assert_eq!(render_with_bodies(&[]), "");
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
    root.plugin(ExtensionContextPlugin, ExtensionContextConfig::default())
        .await
        .unwrap();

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
