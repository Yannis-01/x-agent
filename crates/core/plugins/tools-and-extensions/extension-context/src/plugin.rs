//! 扩展上下文插件：把可用的技能与命令目录、已连接的 MCP 服务器和可派发的
//! 子代理作为静态附件注入每次请求。
//!
//! 模型通过请求消息列表发现 `/name` 形式的技能和命令，需要时调用 `Skill`
//! 工具加载正文。本插件向 `ContextAttachmentsService` 注册一个静态附件段；
//! 每次组装请求时重新求值，因此目录变化无需重新注册即可反映到请求中。
//!
//! 注入由附件服务的四个静态附件段完成，每段各自产出一份清单文本，在界面上显示为
//! 文本片段。附件只保存这一份文本，本插件为它们登记序列化服务，把每份清单作为一条
//! 用户侧文本消息放进请求。各段各自独立成段，段与段之间互不影响：某一段没有
//! 内容时只省略那一段，其余各段照常产出。四段按下列顺序排列：
//!
//! - [`DEFINITION_SECTION_NAME`]：正在运行的代理的定义，包括系统提示和预先载入的
//!   技能。只有带定义的代理（子代理，以及用 `agent` 参数指定了定义的主会话）有
//!   这一段，见 `agent_definition` 模块。
//! - [`SECTION_NAME`]：当前可用的技能与命令。
//! - [`MCP_SECTION_NAME`]：已连接的 MCP 服务器和各自的工具数。
//! - [`AGENT_SECTION_NAME`]：可以派发的子代理。
//!
//! 四段之外，用户在最后一条消息里用 `@` 指定了子代理时，本插件在上下文管理的
//! `post/context` 决策里为它直接派发（不经过模型），并把处理情况作为这次请求的一条附件
//! 追加，见 `agent_mention` 模块。
//!
//! 技能与命令清单只列名称和描述：正文在某一项被使用时才通过 `Skill` 工具进入上下文，
//! 每次请求不携带任何正文。只列出模型可以调用的扩展；每条描述最多
//! 250 个字符。
//!
//! 注入哪些、注入多少由技能搜索的开关决定：
//!
//! - 开启时，只注入常驻的扩展——按使用记录评分最高的 30 项，以及配置中始终
//!   常驻的。其余的由模型通过 `skill_search` 工具查找。
//! - 关闭时，全部注入。
//!
//! 两种情况下，清单中全部描述的总长度都不超过 [`MAX_LISTING_CHARS`] 个字符。
//! 超出时，超出的部分由每条描述平均分摊截断；截断到头的描述只剩名称。
//!
//! MCP 工具本身已经登记为普通工具，这一段只告诉模型有哪些服务器、它们的工具以
//! `mcp__<服务器名>__` 开头。MCP 服务是可选依赖，与其他来源一样在激活时取得句柄，
//! 所以宿主要先挂载 MCP 插件，再挂载本插件。
//!
//! 子代理清单只有名称和描述，取自子代理目录。派发工具的说明不列出可用的子代理，
//! 模型据此得知有哪些子代理可以委托。内置、插件、项目级和用户级的定义都在目录里：
//! 插件携带的子代理由插件管理登记，随插件的启停出现和消失。`mode` 为 `primary`
//! 的定义不能作为子代理派发，不列出。
//! 全部描述的总长度不超过 [`MAX_AGENT_LISTING_CHARS`] 个字符。子代理目录也是
//! 可选依赖，同样在激活时取得句柄。
//!
//! 附件服务和四个来源都是可选依赖：缺少附件服务时插件不注册任何内容；
//! 缺少某个来源时只是不列那一类。

use crate::agent_definition::DEFINITION_SECTION_NAME;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    AgentDisposedEvent, AgentLoopStartEvent,
};
use context_management_contracts::DecisionAction;
use context_management_contracts::context::PostContextDecision;
use context_management_contracts::context::context_attachments::{
    AttachmentContext, AttachmentSerializeService, attachment_subtype,
};
use context_management_contracts::context::service::ContextPostContextEvent;
use context_management_contracts::context::service::context_attachments::ContextAttachmentsService;
use context_management_contracts::session::SessionError;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{AttachmentMessage, AttachmentMessageExt};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{
    CallbackError, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext,
    ServiceVisibility,
};
use core_contracts::structured_model::{AdapterMessage, MessageContent, Role};
use mcp_contracts::{McpServerSummary, McpService};
use skill_command_contracts::{
    CommandCatalogService, ExtensionScope, SkillCatalogService, SlashCommandOrigin,
    SlashCommandRegistryService,
};
use std::{convert::Infallible, io, sync::Arc};
use subagent_contracts::SubagentService;
use subagent_management_contracts::{AgentMode, AgentSource, SubagentCatalogService};

/// 技能与命令清单所在的静态附件段的名称。附件服务按名称去重，因此同一运行时内是唯一的。
pub const SECTION_NAME: &str = "available_extensions";

/// 已连接的 MCP 服务器清单所在的静态附件段的名称。
pub const MCP_SECTION_NAME: &str = "connected_mcp_servers";

/// 子代理清单所在的静态附件段的名称。
pub const AGENT_SECTION_NAME: &str = "available_subagents";

/// 一条描述在清单中的最大长度（字符数）。超出时截断并加上省略标记。
pub const MAX_LISTING_DESC_CHARS: usize = 250;

/// 清单中全部描述的总长度上限（字符数）。
pub const MAX_LISTING_CHARS: usize = 8000;

/// 子代理清单中全部描述的总长度上限（字符数）。
///
/// 插件可以带来数量较多的子代理，而清单每一轮都进入请求，所以单独设一个
/// 比技能与命令清单更小的上限。
pub const MAX_AGENT_LISTING_CHARS: usize = 4000;

/// 环境变量：清单中全部描述总长度的上限（字符数）。设置时优先于
/// [`MAX_LISTING_CHARS`]。
pub const CHAR_BUDGET_VARIABLE: &str = "SLASH_COMMAND_TOOL_CHAR_BUDGET";

/// 截断描述时加在末尾的省略标记。
const ELLIPSIS: &str = "…";

/// 一条目录记录在附件中的一行。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    /// 技能或命令的名称。
    pub name: String,
    /// 已经合并了使用时机、并截到单条上限的描述。只列名称的记录为空串。
    pub description: String,
    /// 来自内置来源。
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
pub(crate) fn truncate(text: &str, limit: usize) -> String {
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

/// 清单中全部描述的总长度上限（字符数）。环境变量
/// `SLASH_COMMAND_TOOL_CHAR_BUDGET` 设置了绝对值时，以它为准。
pub fn listing_budget() -> usize {
    crate::env_access::ENVIRONMENT
        .var_os(CHAR_BUDGET_VARIABLE)
        .and_then(|value| value.into_string().ok())
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(MAX_LISTING_CHARS)
}

/// 让全部描述的总长度不超过 `budget` 个字符。
///
/// 超出的部分由每条带描述的记录平均分摊：每条截去同样多的字符。描述比
/// 分摊额短的截到只剩名称，它没能让出的部分由其余描述继续分摊，直到总长度
/// 不超过上限。所以描述越长的截去得越多。只列名称的记录没有描述，不参与
/// 分摊。
pub fn apply_budget(entries: &mut [Entry], budget: usize) {
    loop {
        let described: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| !entry.description.is_empty())
            .map(|(index, _)| index)
            .collect();
        let total: usize = described
            .iter()
            .map(|&index| entries[index].description.chars().count())
            .sum();
        if total <= budget || described.is_empty() {
            return;
        }
        let cut = (total - budget).div_ceil(described.len());
        for index in described {
            let entry = &mut entries[index];
            let keep = entry.description.chars().count().saturating_sub(cut);
            entry.description = if keep == 0 {
                String::new()
            } else {
                truncate(&entry.description, keep)
            };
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
/// `disable-model-invocation` 关闭了对模型可见性的扩展、从斜杠命令工具中隐藏
/// 的命令，都不列出。`name-only` 状态的技能只列名称。
///
/// 技能搜索开启时，再只保留常驻的扩展，见模块说明。其他插件登记在斜杠注册表
/// 中的命令（例如 `/info`）不在两个目录里，也不在搜索的范围里，始终列出。
pub fn collect(
    skills: Option<&SkillCatalogService>,
    commands: Option<&CommandCatalogService>,
    registry: Option<&SlashCommandRegistryService>,
) -> Vec<Entry> {
    let mut entries = Vec::new();
    // 其他插件登记在斜杠注册表中的命令，以注册表中的描述为准。它们先加入，
    // 同名时下面的去重保留它们。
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
    let outside_registry = entries.len();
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
        // A conditional skill that is not activated yet is not offered to the model.
        for skill in skills.list_available().unwrap_or_default() {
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

    // 技能搜索开启时只保留常驻的扩展。常驻名单由技能目录按使用记录评出。
    if let Some(skills) = skills
        && skills.skill_search_enabled()
    {
        let candidates: Vec<String> = entries[outside_registry..]
            .iter()
            .map(|entry| entry.name.clone())
            .collect();
        // 评不出名单（例如读不到目录）时按全部常驻处理，不影响模型使用扩展。
        let resident = skills.resident_names(&candidates).unwrap_or_default();
        let mut kept: Vec<Entry> = entries[..outside_registry].to_vec();
        kept.extend(
            entries[outside_registry..]
                .iter()
                .filter(|entry| resident.contains(&entry.name))
                .cloned(),
        );
        entries = kept;
    }
    apply_budget(&mut entries, listing_budget());
    entries
}

/// 技能搜索开启时，在清单之后告诉模型怎样找到没有列出的扩展。
const SEARCH_NOTE: &str = "这里只列出常用的扩展。需要其他技能或命令时，先用 skill_search 工具按关键词查找，\
     再用 Skill 工具加载找到的那一项。\n";

/// MCP 服务器清单开头的说明：告诉模型这些服务器的工具在哪里。
const MCP_HEADER: &str = "已连接的 MCP 服务器。它们的工具已经在可用工具里，\
     名称以 `mcp__<服务器名>__` 开头：\n";

/// 把已连接的 MCP 服务器渲染成清单：名称和各自的工具数。没有服务器时返回空串。
pub fn render_mcp(servers: &[McpServerSummary]) -> String {
    if servers.is_empty() {
        return String::new();
    }
    let mut out = String::from(MCP_HEADER);
    for server in servers {
        if server.tool_count == 0 {
            out.push_str("- `");
            out.push_str(&server.name);
            out.push_str("`：没有提供工具\n");
        } else {
            out.push_str(&format!(
                "- `{}`：{} 个工具\n",
                server.name, server.tool_count
            ));
        }
    }
    out
}

/// 子代理清单开头的说明：告诉模型怎样把任务交给其中的一项。
///
/// 派发工具 `Agent` 由 `subagent` 插件注册。这里只在文字里提到它的名字，不依赖那个
/// 插件；工具改名时这段说明要跟着改。用户用 `@` 指定了子代理的那次请求另有
/// `requested_subagents` 一段，它说明那次指定的处理情况，优先于这里的通用做法。
const AGENT_HEADER: &str = "可用子代理。一项任务可以交给子代理在独立的上下文里完成，\
     并且下面有合适的子代理时，调用 Agent 工具，subagent_type 填写它的名称，\
     名称区分大小写。没有合适的子代理时不要填写 subagent_type，\
     此时使用通用子代理。用户在消息里用 @ 指定了子代理时，\
     按“用户指定的子代理”那一段的说明处理。\n";

/// 可以作为子代理派发的定义，带截到单条上限的描述。
///
/// 取自子代理目录。目录返回的是同名裁决后胜出的定义，已经包含内置、插件、
/// 项目级和用户级四个来源。`mode` 为 `primary` 的定义不能作为子代理派发，
/// 不列出。
///
/// 目录读不出定义时返回空列表，此时不产出子代理清单。全部描述的总长度不超过
/// [`MAX_AGENT_LISTING_CHARS`] 个字符，超出时由各条描述平均分摊截断。
pub fn collect_agents(catalog: &SubagentCatalogService) -> Vec<Entry> {
    let mut entries: Vec<Entry> = catalog
        .list()
        .unwrap_or_default()
        .into_iter()
        .filter(|agent| agent.config.mode != AgentMode::Primary)
        .map(|agent| Entry {
            description: truncate(&agent.description, MAX_LISTING_DESC_CHARS),
            name: agent.name,
            bundled: agent.source == AgentSource::Builtin,
            name_only: false,
        })
        .collect();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries.dedup_by(|a, b| a.name == b.name);
    apply_budget(&mut entries, MAX_AGENT_LISTING_CHARS);
    entries
}

/// 把子代理清单渲染成附件文本。没有可用的子代理时返回空串。
///
/// 名称原样列出，包括内置子代理的大写形式：派发时按名称精确查找。
pub fn render_agents(entries: &[Entry]) -> String {
    if entries.is_empty() {
        return String::new();
    }
    let mut out = String::from(AGENT_HEADER);
    for entry in entries {
        if entry.description.is_empty() {
            out.push_str(&format!("- `{}`{}", entry.name, '\n'));
        } else {
            out.push_str(&format!(
                "- `{}`: {}{}",
                entry.name, entry.description, '\n'
            ));
        }
    }
    out
}

/// 当前模型可以调用的技能与命令，已渲染成附件文本。没有可用的扩展时返回空串。
fn extension_listing(
    registry: Option<&SlashCommandRegistryService>,
    skills: Option<&SkillCatalogService>,
    commands: Option<&CommandCatalogService>,
) -> String {
    let entries = collect(skills, commands, registry);
    if entries.is_empty() {
        return String::new();
    }
    let mut listing = render(&entries);
    if skills.is_some_and(|skills| skills.skill_search_enabled()) {
        listing.push_str(SEARCH_NOTE);
    }
    listing
}

/// 已连接的 MCP 服务器，已渲染成附件文本。没有连接的服务器时返回空串。
fn mcp_listing(mcp: Option<&McpService>) -> String {
    mcp.map(|mcp| render_mcp(&mcp.connected_servers()))
        .unwrap_or_default()
}

/// 可以派发的子代理，已渲染成附件文本。没有可用的子代理时返回空串。
///
/// 子代理目录在每次求值时重新查询，定义文件和插件的启停变化自动生效。
fn agent_listing(agents: Option<&SubagentCatalogService>) -> String {
    agents
        .map(|catalog| render_agents(&collect_agents(catalog)))
        .unwrap_or_default()
}

/// 把一段清单文本变成一条附件消息。清单为空时返回空向量，此时不产出附件，
/// 避免往请求里塞一条空消息。
fn listing_attachment(subtype: &'static str, listing: String) -> Vec<AttachmentMessage> {
    if listing.is_empty() {
        Vec::new()
    } else {
        vec![AttachmentMessage::text(subtype, listing)]
    }
}

/// 扩展上下文插件：把当前可用的技能和命令、已连接的 MCP 服务器和可派发的
/// 子代理登记为每次请求的静态上下文，模型据此发现可以调用哪些扩展、
/// 可以委托哪些子代理。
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
            .optional::<McpService>()
            .optional::<SubagentCatalogService>()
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
        // 已连接的 MCP 服务器随连接变化，句柄在每次求值时给出当前的摘要。
        let mcp = context
            .service_snapshot::<McpService>()
            .ok()
            .map(|arc| (*arc).clone());
        // 子代理目录每次求值时重新查询，定义文件和插件的启停变化自动生效。
        let agents = context
            .service_snapshot::<SubagentCatalogService>()
            .ok()
            .map(|arc| (*arc).clone());

        // 第一步：登记清单附件的序列化服务。三段清单共用同一个附件类型，所以只登记一次。
        // 同一提供方类型只允许登记一次；已经登记过说明本进程里另有一个实例在负责
        // 技能列表，此时不重复登记，也不视为错误。
        match attachments.api.register_attachment_serialize_service(
            attachment_subtype::SKILL_LISTING,
            Box::new(SkillListingSerializer),
        ) {
            Ok(()) => {}
            Err(SessionError::InvalidInput(_)) => {}
            Err(error) => return Err(io::Error::other(format!("{error:?}"))),
        }

        // 第二步：登记四个静态附件段。每段在自己的闭包里按请求重新求值，目录和连接
        // 变化自动生效；某一段没有内容时只省略那一段，不影响其余各段。
        //
        // 后面某一段登记失败时，先把已经登记的各段注销再返回错误。否则它们会留在
        // 服务里，而本插件已经激活失败，没有人再负责注销它们。
        let register = |name: &'static str, listing: Box<dyn Fn() -> String + Send + Sync>| {
            attachments.api.register_static_section(
                name,
                Arc::new(move |_context: &AttachmentContext| {
                    Ok(listing_attachment(
                        attachment_subtype::SKILL_LISTING,
                        listing(),
                    ))
                }),
            )
        };

        // 代理定义：系统提示和预先载入的技能，按会话取用，见 `agent_definition` 模块。
        // 它排在各段清单之前。运行时的通知事件从运行时根上下文发出，订阅时要声明为
        // 全局监听才能收到。
        //
        // 同一个通知里还记下一个会话是不是主会话，供用户用 `@` 指定子代理时的直接派发
        // 使用，见 `agent_mention` 模块。
        let definitions = Arc::new(crate::agent_definition::AgentDefinitions::default());
        let observing = Arc::clone(&definitions);
        let preloading = skills.clone();
        let invocations = Arc::new(crate::agent_mention::Invocations::default());
        let observing_sessions = Arc::clone(&invocations);
        context
            .on::<AgentLoopStartEvent>(
                Listener::<AgentLoopStartEvent>::observer(move |_, payload| {
                    let definitions = Arc::clone(&observing);
                    let skills = preloading.clone();
                    let invocations = Arc::clone(&observing_sessions);
                    async move {
                        let agent = &payload.properties.agent_context;
                        definitions.record(agent, skills.as_ref());
                        invocations.observe(agent);
                        Ok::<(), CallbackError>(())
                    }
                })
                .options(ListenerOptions::global()),
            )
            .map_err(io::Error::other)?;
        let forgetting = Arc::clone(&definitions);
        let closing = Arc::clone(&invocations);
        context
            .on::<AgentDisposedEvent>(
                Listener::<AgentDisposedEvent>::sync(move |_, payload| {
                    let session = payload.properties.identity.session_id.to_string();
                    forgetting.forget(&session);
                    closing.forget(&session);
                    Ok(())
                })
                .options(ListenerOptions::global()),
            )
            .map_err(io::Error::other)?;
        let definition = attachments.api.register_static_section(
            DEFINITION_SECTION_NAME,
            Arc::new(move |context: &AttachmentContext| {
                let listing = definitions
                    .get(&context.session_id.to_string())
                    .map(|definition| crate::agent_definition::render(&definition))
                    .unwrap_or_default();
                Ok(listing_attachment(
                    attachment_subtype::SKILL_LISTING,
                    listing,
                ))
            }),
        );
        let mut handles = match definition {
            Ok(handle) => vec![handle],
            Err(error) => return Err(io::Error::other(format!("{error:?}"))),
        };
        // 用户用 `@` 指定的子代理：上下文管理组装每次请求时发出 `post/context` 决策，
        // 这时用户这次的输入已经在会话消息里。在这个决策里直接派发，并把处理情况作为
        // 这次请求的附件追加，见 `agent_mention` 模块。派发服务可能晚于本插件挂载，所以
        // 在决策到达时再查找它。
        let mentioning = agents.clone();
        // 事件上下文在激活之后仍然可以用来查找已发布的服务。
        let lookup = context.context().clone();
        context
            .on(
                Listener::<ContextPostContextEvent>::around(move |_, payload, next| {
                    let mentioning = mentioning.clone();
                    let invocations = Arc::clone(&invocations);
                    let lookup = lookup.clone();
                    Box::pin(async move {
                        // 先于下游取用会话编号：载荷交给下游之后就不能再读它。
                        let session_id = payload.session_id.clone();
                        let session = session_id.to_string();
                        let note = mention_note(
                            &lookup,
                            &session_id,
                            &session,
                            mentioning.as_ref(),
                            invocations.as_ref(),
                        )
                        .await;
                        let mut decision: PostContextDecision = next.run(payload).await?;
                        if decision.action == DecisionAction::Final
                            && let Some(note) = note
                        {
                            decision.additional_attachments.extend(listing_attachment(
                                attachment_subtype::SKILL_LISTING,
                                note,
                            ));
                        }
                        Ok(decision)
                    })
                })
                .options(ListenerOptions::global()),
            )
            .map_err(io::Error::other)?;
        let extension = register(SECTION_NAME, {
            let (registry, skills, commands) = (registry.clone(), skills.clone(), commands.clone());
            Box::new(move || {
                extension_listing(registry.as_ref(), skills.as_ref(), commands.as_ref())
            })
        });
        let mcp = register(MCP_SECTION_NAME, {
            let mcp = mcp.clone();
            Box::new(move || mcp_listing(mcp.as_ref()))
        });
        let agent = register(AGENT_SECTION_NAME, {
            let agents = agents.clone();
            Box::new(move || agent_listing(agents.as_ref()))
        });
        // 代理定义那一段已经登记在 `handles` 里；这里登记其余三段。
        for result in [extension, mcp, agent] {
            match result {
                Ok(handle) => handles.push(handle),
                Err(error) => {
                    for handle in handles {
                        let _ = attachments.api.unregister_static_section(handle);
                    }
                    return Err(io::Error::other(format!("{error:?}")));
                }
            }
        }

        // 第三步：取消时注销全部附件段。AttachmentSectionHandle 不是 RAII 句柄：drop
        // 不会注销，不显式调用的话插件释放后附件段会一直留在服务里。
        let cancellation = context.cancellation();
        context
            .spawn_task(async move {
                cancellation.cancelled().await;
                for handle in handles {
                    let _ = attachments.api.unregister_static_section(handle);
                }
            })
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// 组装请求时，处理用户这次输入里用 `@` 指定的子代理，返回应当交给模型的文字。
///
/// 只处理主会话：子代理的输入由模型撰写，其中的 `@` 不是用户写的。会话服务、子代理目录和
/// 派发服务可能晚于本插件挂载，所以在决策到达时再查找它们。会话服务或子代理目录没有挂载
/// 时无法判断；派发服务没有挂载时不派发，文字退回到提醒模型调用派发工具。判断与派发本身
/// 在 [`crate::agent_mention::attachment`] 里。
async fn mention_note(
    lookup: &cordis_plugin_sdk::Context,
    session_id: &core_contracts::SessionId,
    session: &str,
    catalogue: Option<&SubagentCatalogService>,
    invocations: &crate::agent_mention::Invocations,
) -> Option<String> {
    if !invocations.is_main(session) {
        return None;
    }
    let catalogue = catalogue?;
    let sessions = lookup
        .reflect()
        .get::<SessionService>(ServiceVisibility::Published)
        .ok()
        .flatten()?;
    let dispatch = lookup
        .reflect()
        .get::<SubagentService>(ServiceVisibility::Published)
        .ok()
        .flatten();
    // 用户这次的输入在组装请求之前已经写进会话。
    let view = sessions.api.get_session_messages(session_id, None).ok()?;
    // 子代理在发起调用的会话的工作目录里工作；目录随派发请求交给派发模块。
    let directory = sessions.api.get_cwd(session_id).ok();
    crate::agent_mention::attachment(
        &view.messages,
        session,
        catalogue,
        dispatch.as_ref().map(|service| service.subagent.as_ref()),
        invocations,
        directory.as_deref(),
    )
    .await
}

/// 清单附件的序列化服务：清单全文作为一条用户侧文本发给模型。
///
/// 清单来自请求级的静态附件段而不是用户输入，所以由本插件显式登记它的序列化服务。
struct SkillListingSerializer;

impl AttachmentSerializeService for SkillListingSerializer {
    fn serialize_attachment(
        &self,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        let text = attachment.content.as_str().filter(|text| !text.is_empty());
        text.map(|text| AdapterMessage {
            role: Role::User,
            content: MessageContent::Text(text.to_owned()),
        })
        .ok_or_else(|| {
            SessionError::InvalidInput(format!(
                "attachment subtype {:?} has no text content",
                attachment.subtype
            ))
        })
    }
}

mod factory;
pub use factory::{Activation, Factory};
