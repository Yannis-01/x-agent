//! 扩展上下文插件：把可用的技能与命令目录作为静态附件注入每次请求。
//!
//! 模型通过请求消息列表发现 `/name` 形式的技能和命令，需要时调用 `Skill`
//! 工具加载正文。本插件向 `ContextAttachmentsService` 注册一个静态附件段；
//! 每次组装请求时重新求值，因此目录变化无需重新注册即可反映到请求中。
//!
//! 注入分两步，对应附件服务的两个注册入口：
//!
//! 1. 为 `AttachmentType::SkillListing` 注册序列化服务，把技能列表转换成
//!    一条用户侧的附件消息。
//! 2. 注册静态附件段，每次收集时从斜杠注册表（或两个目录）读出当前可用的
//!    扩展，产出一个 `SkillListing` 附件。
//!
//! 清单只列名称和描述：正文在某一項被使用时才通过 `Skill` 工具进入上下文，
//! 每次请求不携带任何正文。
//!
//! 附件服务和三个来源都是可选依赖：缺少附件服务时插件不注册任何内容；
//! 缺少某个来源时只是不列那一类。

use context_management_contracts::context::context_attachments::{
    Attachment, AttachmentContext, AttachmentSerializeService, AttachmentType,
};
use context_management_contracts::context::service::context_attachments::ContextAttachmentsService;
use context_management_contracts::session::{
    Message, MessageBlock, MessageId, MessageKind, MessageRole, SessionError,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};
use skill_command_contracts::{
    CommandCatalogService, SkillCatalogService, SlashCommandRegistryService,
};
use std::{convert::Infallible, io, sync::Arc};

/// 静态附件段的名称。附件服务按名称去重，因此同一运行时内是唯一的。
pub const SECTION_NAME: &str = "available_extensions";

/// 一条目录记录在附件中的一行。
pub struct Entry {
    pub name: String,
    pub description: String,
}

/// 清单开头的说明：告诉模型怎样使用其中的一项。
const LISTING_HEADER: &str = "可用扩展（技能与命令）。用户要求使用其中某一项时，\
     例如“使用 hello 技能”，或者输入以 `/名称` 开头，\
     请调用 Skill 工具加载它，name 填写斜杠后面的名称。\
     正文载入后严格按照正文执行，用户在请求中给出的内容就是这次使用的参数。\n";

/// 把目录记录渲染成附件文本。没有可用资产时返回空串，此时不产出附件。
pub fn render(entries: &[Entry]) -> String {
    if entries.is_empty() {
        return String::new();
    }
    let mut out = String::from(LISTING_HEADER);
    for entry in entries {
        out.push_str(&format!("- `/{}`: {}\n", entry.name, entry.description));
    }
    out
}

/// 从斜杠注册表收集条目：这里列出的就是实际可调用的命令。
///
/// 技能和命令可能同名，而注册表对同一个名称只保留一个处理器（先注册成功的
/// 那个）。直接把两个目录合并会描述一个实际不会被调用的资产，所以索引
/// 以注册表为准。
pub fn collect_registered(registry: &SlashCommandRegistryService) -> Vec<Entry> {
    let mut entries: Vec<Entry> = registry
        .list()
        .into_iter()
        .map(|command| Entry {
            name: command.name,
            description: command.description,
        })
        .collect();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries
}

/// 只有两个目录可用时的回退：合并两个目录的条目。
///
/// 注册表存在时不要使用这个函数：它不知道同名冲突时哪一方真正可调用。
pub fn collect(
    skills: Option<&SkillCatalogService>,
    commands: Option<&CommandCatalogService>,
) -> Vec<Entry> {
    let mut entries = Vec::new();
    if let Some(skills) = skills {
        for skill in skills.list().unwrap_or_default() {
            if skill.enabled {
                entries.push(Entry {
                    name: skill.name,
                    description: skill.description,
                });
            }
        }
    }
    if let Some(commands) = commands {
        for command in commands.list().unwrap_or_default() {
            entries.push(Entry {
                name: command.name,
                description: command.description,
            });
        }
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries.dedup_by(|a, b| a.name == b.name);
    entries
}

/// 当前可调用的扩展，已渲染成附件文本。来源的选择与之前一致：优先注册表。
fn current_listing(
    registry: Option<&SlashCommandRegistryService>,
    skills: Option<&SkillCatalogService>,
    commands: Option<&CommandCatalogService>,
) -> String {
    let entries = match registry {
        Some(registry) => collect_registered(registry),
        None => collect(skills, commands),
    };
    render(&entries)
}

/// 把 `SkillListing` 附件转换成一条用户侧的消息，正文就是清单文本。
///
/// 附件服务对未注册序列化服务的字符串负载有兜底实现，但兜底和此前这里的
/// 实现都把内容包装成附件块（`context.attachment`）。模型接入层只向模型转发
/// 三类内容：文本、工具调用与结果、`kernel.system` 和 `kernel.retrieved_context`
/// 两种系统内容。遇到附件块时它在发出请求之前就返回参数校验错误，而运行时
/// 对这种错误既不报错也不结束，对话会一直停在那里。
///
/// 所以这里显式登记序列化服务，并把清单作为**文本块**交给模型：一条用户侧
/// 消息，内容为清单全文。消息的类别仍然是附件，表明它来自请求级的附件段，
/// 而不是用户输入。
struct SkillListingSerializer;

impl AttachmentSerializeService for SkillListingSerializer {
    fn serialize_attachment(&self, attachment: &Attachment) -> Result<Message, SessionError> {
        let text = attachment
            .content
            .downcast_ref::<String>()
            .ok_or_else(|| SessionError::InvalidInput("skill listing must be a string".into()))?;
        let id = uuid::Uuid::new_v4().to_string();
        Ok(Message {
            id: MessageId(id.clone()),
            uuid: id,
            role: MessageRole::User,
            kind: MessageKind::Attachment,
            content: vec![MessageBlock::Text(text.clone())],
            timestamp: chrono::Utc::now().to_rfc3339(),
            model_response_id: None,
            usage: None,
            synthesized: false,
            is_api_error: false,
            stop_reason: None,
            is_persist: true,
            is_mute: false,
            meta: Default::default(),
        })
    }
}

pub struct ExtensionContextPlugin;

impl Plugin for ExtensionContextPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "codeagent.extension.context"
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, (): &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .optional::<ContextAttachmentsService>()
            .optional::<SlashCommandRegistryService>()
            .optional::<SkillCatalogService>()
            .optional::<CommandCatalogService>()
    }

    async fn apply(&self, context: PluginRunContext, (): &Self::Input) -> Result<(), io::Error> {
        // 没有附件服务就没有注册目标；其余依赖各自可选。
        let Ok(attachments) = context.service_snapshot::<ContextAttachmentsService>() else {
            return Ok(());
        };
        let registry = context
            .service_snapshot::<SlashCommandRegistryService>()
            .ok()
            .map(|arc| (*arc).clone());
        let skills = context
            .service_snapshot::<SkillCatalogService>()
            .ok()
            .map(|arc| (*arc).clone());
        let commands = context
            .service_snapshot::<CommandCatalogService>()
            .ok()
            .map(|arc| (*arc).clone());

        // 第一步：登记序列化服务。同一类型只允许登记一次；已经登记过说明
        // 本进程里另有一个实例在负责技能列表，此时不重复登记，也不视为错误。
        match attachments.api.register_attachment_serialize_service(
            AttachmentType::SkillListing,
            Box::new(SkillListingSerializer),
        ) {
            Ok(()) => {}
            Err(SessionError::InvalidInput(_)) => {}
            Err(error) => return Err(io::Error::other(format!("{error:?}"))),
        }

        // 第二步：登记静态附件段。每次请求重新求值，目录变化自动生效。
        let handle = attachments
            .api
            .register_static_section(
                SECTION_NAME,
                Arc::new(move |_: &AttachmentContext| {
                    let listing =
                        current_listing(registry.as_ref(), skills.as_ref(), commands.as_ref());
                    // 没有可用扩展时不产出附件，避免往请求里塞一条空消息。
                    if listing.is_empty() {
                        return Vec::new();
                    }
                    vec![Attachment {
                        r#type: AttachmentType::SkillListing,
                        content: Arc::new(listing),
                    }]
                }),
            )
            .map_err(|error| io::Error::other(format!("{error:?}")))?;

        // AttachmentSectionHandle 不是 RAII 句柄：drop 不会注销。取消时显式调
        // unregister_static_section，否则插件释放后附件段会一直留在服务里。
        let cancellation = context.cancellation();
        context
            .spawn_task(async move {
                cancellation.cancelled().await;
                let _ = attachments.api.unregister_static_section(handle);
            })
            .map_err(io::Error::other)?;
        Ok(())
    }
}

mod factory;
pub use factory::{Activation, Factory};
