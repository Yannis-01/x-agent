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
//! 清单只列名称和描述：正文在某一项被使用时才通过 `Skill` 工具进入上下文，
//! 每次请求不携带任何正文。只列出模型可以调用的扩展；每条描述最多
//! 250 个字符，全部描述的总长度不超过上下文窗口的 1%，超出时先截短描述，
//! 再退化为只列名称。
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
    CommandCatalogService, ExtensionScope, SkillCatalogService, SlashCommandOrigin,
    SlashCommandRegistryService,
};
use std::{convert::Infallible, io, sync::Arc};

/// 静态附件段的名称。附件服务按名称去重，因此同一运行时内是唯一的。
pub const SECTION_NAME: &str = "available_extensions";

/// 一条描述在清单中的最大长度（字符数）。超出时截断并加上省略标记。
pub const MAX_LISTING_DESC_CHARS: usize = 250;

/// 清单中全部描述的总预算占上下文窗口的默认比例。配置项
/// `skillBudgetPercent` 可以调整它。
pub const SKILL_BUDGET_CONTEXT_PERCENT: f64 = 0.01;

/// 环境变量：清单总预算的绝对值（字符数）。设置时优先于按比例计算的预算。
pub const CHAR_BUDGET_VARIABLE: &str = "SLASH_COMMAND_TOOL_CHAR_BUDGET";

/// 非内置扩展的描述平分预算后，少于这个长度时改为只列名称。
pub const MIN_LISTING_DESC_CHARS: usize = 40;

/// 截断描述时加在末尾的省略标记。
const ELLIPSIS: &str = "…";

/// 一条目录记录在附件中的一行。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    pub name: String,
    /// 已经合并了使用时机、并截到单条上限的描述。只列名称的记录为空串。
    pub description: String,
    /// 内置扩展的描述保留全文，不参与预算的平分。
    pub bundled: bool,
    /// 处于“只显示名称”的状态：清单中只有名称。
    pub name_only: bool,
}

/// 清单开头的说明：告诉模型怎样使用其中的一项。
const LISTING_HEADER: &str = "可用扩展（技能与命令）。用户要求使用其中某一项时，\
     例如“使用 hello 技能”，或者输入以 `/名称` 开头，\
     请调用 Skill 工具加载它，name 填写斜杠后面的名称。\
     正文载入后严格按照正文执行，用户在请求中给出的内容就是这次使用的参数。\n";

/// 把文本截到至多 `limit` 个字符；发生截断时用省略标记结尾。
fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.trim().to_owned();
    }
    let mut out: String = text.chars().take(limit.saturating_sub(1)).collect();
    out.push_str(ELLIPSIS);
    out
}

/// 一条记录的描述：把使用时机合并到描述之后，再截到单条上限。两者共用
/// 这个上限。
pub fn describe(description: &str, when_to_use: Option<&str>) -> String {
    let combined = match when_to_use.map(str::trim) {
        Some(when) if !when.is_empty() && !description.contains(when) => {
            format!("{description} {when}")
        }
        _ => description.to_owned(),
    };
    truncate(&combined, MAX_LISTING_DESC_CHARS)
}

/// 清单中全部描述的总预算（字符数）：上下文窗口乘以 `percent`。环境变量
/// [`CHAR_BUDGET_VARIABLE`] 设置了绝对值时，以它为准。
pub fn total_budget_chars(context_window: u64, percent: f64) -> usize {
    if let Some(budget) = std::env::var_os(CHAR_BUDGET_VARIABLE)
        .and_then(|value| value.into_string().ok())
        .and_then(|value| value.trim().parse::<usize>().ok())
    {
        return budget;
    }
    let percent = if percent > 0.0 {
        percent
    } else {
        SKILL_BUDGET_CONTEXT_PERCENT
    };
    ((context_window as f64) * percent).floor() as usize
}

/// 把总预算分给各条描述。内置扩展的描述保留全文，剩下的预算由其他扩展
/// 平分；平分后不足 [`MIN_LISTING_DESC_CHARS`] 时，这些扩展只列名称。
pub fn apply_budget(entries: &mut [Entry], budget: usize) {
    let bundled_chars: usize = entries
        .iter()
        .filter(|entry| entry.bundled)
        .map(|entry| entry.description.chars().count())
        .sum();
    let shared = entries
        .iter()
        .filter(|entry| !entry.bundled && !entry.name_only)
        .count();
    if shared == 0 {
        return;
    }
    let share = budget.saturating_sub(bundled_chars) / shared;
    for entry in entries
        .iter_mut()
        .filter(|entry| !entry.bundled && !entry.name_only)
    {
        if share < MIN_LISTING_DESC_CHARS {
            entry.description.clear();
        } else {
            entry.description = truncate(&entry.description, share);
        }
    }
}

/// 把目录记录渲染成附件文本。没有可用资产时返回空串，此时不产出附件。
pub fn render(entries: &[Entry]) -> String {
    if entries.is_empty() {
        return String::new();
    }
    let mut out = String::from(LISTING_HEADER);
    for entry in entries {
        if entry.description.is_empty() {
            out.push_str(&format!("- `/{}`{}", entry.name, '\n'));
        } else {
            out.push_str(&format!(
                "- `/{}`: {}{}",
                entry.name, entry.description, '\n'
            ));
        }
    }
    out
}

/// 模型可以调用的扩展，带预算处理后的描述。
///
/// 同名的技能和命令以斜杠注册表记录的归属为准：`Skill` 工具加载的是注册表
/// 认可的那一方，清单只描述这一方。没有注册表时命令优先，与 `Skill` 工具
/// 在这种情况下的规则一致。
///
/// 清单只列出模型可以调用的扩展：`off` 和 `user-only` 状态的技能、文件头用
/// `disable-model-invocation` 关闭了模型调用的扩展、从斜杠命令工具中隐藏的
/// 命令，都不列出。`name-only` 状态的技能只列名称。
pub fn collect(
    skills: Option<&SkillCatalogService>,
    commands: Option<&CommandCatalogService>,
    registry: Option<&SlashCommandRegistryService>,
    budget: usize,
) -> Vec<Entry> {
    let mut entries = Vec::new();
    // 其他插件登记在斜杠注册表中的命令（例如 `/info`）不在两个目录里，以注册表
    // 中的描述为准。它们先加入，同名时下面的去重保留它们。
    if let Some(registry) = registry {
        for command in registry.list() {
            if command.origin == SlashCommandOrigin::Other {
                entries.push(Entry {
                    name: command.name,
                    description: describe(&command.description, None),
                    bundled: false,
                    name_only: false,
                });
            }
        }
    }
    // 再收集命令：没有注册表时命令优先，下面的去重保留先出现的记录。
    if let Some(commands) = commands {
        for command in commands.list().unwrap_or_default() {
            if !command.listed_for_model() {
                continue;
            }
            let skill_wins = registry.is_some_and(|registry| {
                registry.origin_of(&command.name) == Some(SlashCommandOrigin::Skill)
            });
            if skill_wins {
                continue;
            }
            entries.push(Entry {
                name: command.name,
                description: describe(&command.description, None),
                bundled: command.scope == ExtensionScope::Builtin,
                name_only: false,
            });
        }
    }
    if let Some(skills) = skills {
        for skill in skills.list().unwrap_or_default() {
            if !skill.listed_for_model() {
                continue;
            }
            let command_wins = registry.is_some_and(|registry| {
                registry.origin_of(&skill.name) == Some(SlashCommandOrigin::Command)
            });
            if command_wins {
                continue;
            }
            // `name-only` 状态的技能只列名称，不携带描述。
            entries.push(Entry {
                description: if skill.state.name_only() {
                    String::new()
                } else {
                    describe(&skill.description, skill.when_to_use.as_deref())
                },
                name: skill.name,
                bundled: skill.scope == ExtensionScope::Builtin,
                name_only: skill.state.name_only(),
            });
        }
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries.dedup_by(|a, b| a.name == b.name);
    apply_budget(&mut entries, budget);
    entries
}

/// 当前模型可以调用的扩展，已渲染成附件文本。
fn current_listing(
    registry: Option<&SlashCommandRegistryService>,
    skills: Option<&SkillCatalogService>,
    commands: Option<&CommandCatalogService>,
    context_window: u64,
) -> String {
    // 启用技能搜索工具时不注入清单：模型按需搜索，两种方式互斥，不存在
    // “工具在场，同时注入清单”的中间状态。
    if skills.is_some_and(|skills| skills.skill_search_enabled()) {
        return String::new();
    }
    let percent = skills
        .map(|skills| skills.listing_budget_percent())
        .unwrap_or(SKILL_BUDGET_CONTEXT_PERCENT);
    let entries = collect(
        skills,
        commands,
        registry,
        total_budget_chars(context_window, percent),
    );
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
                Arc::new(move |context: &AttachmentContext| {
                    let listing = current_listing(
                        registry.as_ref(),
                        skills.as_ref(),
                        commands.as_ref(),
                        context.context_window,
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
