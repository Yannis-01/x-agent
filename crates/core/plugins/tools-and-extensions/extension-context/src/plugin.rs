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
//! 清单默认只列名称和描述，正文在被使用时才进入上下文。模型拿不到 `Skill`
//! 工具时，可以用 [`ExtensionContextConfig::include_bodies`] 退回把正文
//! 也放进清单的做法，代价是每次请求都携带全部正文。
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
    CommandCatalogService, SkillCatalogService, SlashCommandOrigin, SlashCommandRegistryService,
};
use std::{convert::Infallible, io, sync::Arc};

/// 静态附件段的名称。附件服务按名称去重，因此同一运行时内是唯一的。
pub const SECTION_NAME: &str = "available_extensions";

/// 上下文注入插件的配置。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExtensionContextConfig {
    /// 是否把每一项的正文也放进清单。
    ///
    /// 模型能调用 `Skill` 工具时保持关闭：清单只占名称和描述的篇幅，正文在
    /// 某一项被使用时才进入上下文。只有在模型拿不到这个工具、又需要它按
    /// 正文执行时才打开，这时每次请求都会携带全部正文。
    pub include_bodies: bool,
}

/// 一条目录记录在附件中的一行。
pub struct Entry {
    pub name: String,
    pub description: String,
}

/// 单项正文最多放进上下文的字符数。
pub const MAX_BODY_CHARS: usize = 4_000;
/// 全部正文合计最多放进上下文的字符数；超出部分只列名称和描述。
pub const MAX_TOTAL_BODY_CHARS: usize = 16_000;

/// 只列名称和描述时清单开头的说明。
const LISTING_HEADER: &str = "可用扩展（技能与命令）。用户要求使用其中某一项时，\
     例如“使用 hello 技能”，或者输入以 `/名称` 开头，\
     请调用 Skill 工具加载它，name 填写斜杠后面的名称。\
     正文载入后严格按照正文执行，用户在请求中给出的内容就是这次使用的参数。\n";

/// 连同正文一起列出时清单开头的说明。
const BODIED_LISTING_HEADER: &str = "可用扩展（技能与命令）。每一项的正文就是使用它时要遵循的指令：\n\
     用户在输入中以 `/名称` 开头时，服务端会载入该项的正文并执行；\
     用户用自然语言要求使用其中某一项时（例如“使用 hello 技能”），\
     直接按该项的正文执行。\n";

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

/// 把目录记录连同正文渲染成附件文本，模型据此不借助工具就能使用它们。
///
/// 模型不一定能调用加载技能的工具，所以每一项的正文直接放在上下文里：
/// 用户在输入中写 `/名称` 时由服务端载入正文，用户用自然语言提出要求时，
/// 模型按上下文里的正文执行。正文超过单项上限或合计上限时截断或省略，
/// 并在清单里注明，清单本身不会无限增长。
pub fn render_with_bodies(entries: &[(Entry, Option<String>)]) -> String {
    if entries.is_empty() {
        return String::new();
    }
    let mut out = String::from(BODIED_LISTING_HEADER);
    let mut budget = MAX_TOTAL_BODY_CHARS;
    for (entry, body) in entries {
        out.push_str(&format!("- `/{}`: {}\n", entry.name, entry.description));
        let body = body
            .as_deref()
            .map(|body| body.trim())
            .filter(|body| !body.is_empty());
        let text = match body {
            Some(body) if budget > 0 => {
                let (text, truncated) = fit(body, MAX_BODY_CHARS.min(budget));
                budget -= text.chars().count();
                let mut text = indented(text);
                if truncated {
                    text.insert_str(0, "  （正文过长，已截断）\n");
                }
                text
            }
            Some(_) => "  （正文过长，未纳入上下文）\n".to_owned(),
            None => "  （正文不可用）\n".to_owned(),
        };
        out.push_str("  正文：\n");
        out.push_str(&text);
    }
    out
}

/// 截取至多 `limit` 个字符，返回截取结果和是否发生了截断。
fn fit(text: &str, limit: usize) -> (&str, bool) {
    match text.char_indices().nth(limit) {
        Some((index, _)) => (&text[..index], true),
        None => (text, false),
    }
}

/// 正文逐行缩进，保持它隶属于清单中的那一项。
fn indented(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        out.push_str("  ");
        out.push_str(line);
        out.push('\n');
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
///
/// 默认只列名称和描述；`include_bodies` 打开时连同正文一起列出。
fn current_listing(
    registry: Option<&SlashCommandRegistryService>,
    skills: Option<&SkillCatalogService>,
    commands: Option<&CommandCatalogService>,
    include_bodies: bool,
) -> String {
    let entries = match registry {
        Some(registry) => collect_registered(registry),
        None => collect(skills, commands),
    };
    if !include_bodies {
        return render(&entries);
    }
    let entries: Vec<(Entry, Option<String>)> = entries
        .into_iter()
        .map(|entry| {
            let body = body_of(registry, skills, commands, &entry.name);
            (entry, body)
        })
        .collect();
    render_with_bodies(&entries)
}

/// 读取一项的正文。
///
/// 注册表记录了每一项由技能还是命令提供，所以到对应的目录里读取；没有注册表
/// 时依次尝试两个目录。由其他插件注册的命令没有对应的目录，取不到正文。
fn body_of(
    registry: Option<&SlashCommandRegistryService>,
    skills: Option<&SkillCatalogService>,
    commands: Option<&CommandCatalogService>,
    name: &str,
) -> Option<String> {
    let from_skills = || {
        skills
            .and_then(|catalogue| catalogue.get(name).ok())
            .map(|skill| skill.content)
    };
    let from_commands = || {
        commands
            .and_then(|catalogue| catalogue.get(name).ok())
            .map(|command| command.content)
    };
    match registry.map(|registry| registry.origin_of(name)) {
        Some(Some(SlashCommandOrigin::Skill)) => from_skills(),
        Some(Some(SlashCommandOrigin::Command)) => from_commands(),
        Some(_) => None,
        None => from_skills().or_else(from_commands),
    }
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
        })
    }
}

pub struct ExtensionContextPlugin;

impl Plugin for ExtensionContextPlugin {
    type Config = ExtensionContextConfig;
    type Input = ExtensionContextConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "codeagent.extension.context"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .optional::<ContextAttachmentsService>()
            .optional::<SlashCommandRegistryService>()
            .optional::<SkillCatalogService>()
            .optional::<CommandCatalogService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), io::Error> {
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
        let include_bodies = config.include_bodies;
        let handle = attachments
            .api
            .register_static_section(
                SECTION_NAME,
                Arc::new(move |_: &AttachmentContext| {
                    let listing = current_listing(
                        registry.as_ref(),
                        skills.as_ref(),
                        commands.as_ref(),
                        include_bodies,
                    );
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
