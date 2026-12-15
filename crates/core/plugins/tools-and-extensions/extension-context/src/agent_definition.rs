//! 代理定义里需要在上下文里生效的两项内容：定义的系统提示，以及 `skills` 字段
//! 要求预先载入的技能。
//!
//! 派发层把一份代理定义整理成实例配置；运行时在每次循环开始之前，用通知事件
//! `agent-runtime/agent.loop_start` 把实例配置发给订阅方，由订阅方自行处理其中的
//! 字段。本模块保存按会话记下的内容：
//!
//! - **系统提示**：实例配置里的 `system_prompt`。只有带定义的代理（子代理，以及用
//!   `agent` 参数指定了定义的主会话）才有内容，普通的主会话为空。
//! - **预先载入的技能**：实例配置的 `presenter.skills` 列出的技能。每一项只载入一次，
//!   引用了不存在的技能，或者技能当前不能载入时，按设计的说明静默忽略。
//!
//! [`render`] 把它们渲染成一段文本，由插件作为静态附件注入这个会话的每次请求。
//! 代理实例关闭时（`agent-runtime/agent.disposed`）清除记录。
//!
//! 关于系统提示的过渡说明：按设计，定义的系统提示应当由上下文管理用作子会话
//! 真正的系统提示，目前那个模块还没有读取实例配置里的这一项。在这里它作为一条
//! 用户侧的文本进入请求，让子代理先按照定义行事。上下文管理接入之后，应当停用
//! 这里的注入，避免同一段内容出现两次。

use agent_runtime_contracts::execution_and_scheduling::AgentContext;
use skill_command_contracts::{Caller, SkillCatalogService};
use std::{collections::BTreeMap, collections::BTreeSet, sync::Mutex};

/// 代理定义所在的静态附件段的名称。附件服务按名称去重，因此同一运行时内是唯一的。
pub const DEFINITION_SECTION_NAME: &str = "agent_definition";

/// 注入的系统提示的最大长度（字符数）。超出时截断并加上省略标记。
pub const MAX_SYSTEM_PROMPT_CHARS: usize = 16000;

/// 每一个预先载入的技能正文的最大长度（字符数）。超出时截断并加上省略标记。
pub const MAX_SKILL_CHARS: usize = 12000;

/// 全部预先载入的技能正文的总长度上限（字符数）。超出时，排在后面的技能不再注入。
pub const MAX_SKILLS_CHARS: usize = 32000;

/// 最多记录多少个会话。代理实例关闭时会清除记录；达到这个数量时，清除记录最早
/// 的另一个会话。
const MAX_SESSIONS: usize = 256;

/// 系统提示之前的说明。
const ROLE_HEADER: &str = "你这次的身份和工作方式。下面的内容来自你的代理定义，\
     在整个会话里都要按照它行事：\n";

/// 预先载入的技能之前的说明。
const SKILLS_HEADER: &str = "预先载入的技能。你的代理定义要求开始前载入下面这些技能，\
     正文已经在这里，按照它们执行，不需要再用 Skill 工具加载：\n";

/// 一个预先载入的技能及其正文。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreloadedSkill {
    /// 技能的名称。
    pub name: String,
    /// 技能的正文，已截到 [`MAX_SKILL_CHARS`] 个字符。
    pub content: String,
}

/// 一个会话的代理定义在上下文里要生效的内容。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AgentDefinition {
    /// 定义里的系统提示。普通的主会话，或者定义没有正文时为空。
    pub system_prompt: String,
    /// 已经载入的技能，按定义里出现的顺序。
    pub skills: Vec<PreloadedSkill>,
    /// 已经处理过的技能名称。同一次代理实例的后续运行不再重复载入。
    loaded: BTreeSet<String>,
}

/// 按会话保存的代理定义内容。
///
/// 记录发生在 `agent-runtime/agent.loop_start` 的订阅方里，读取发生在组装请求
/// 的时候，两者可能在不同的线程上，所以用一把短时间持有的锁。
#[derive(Default)]
pub struct AgentDefinitions {
    sessions: Mutex<BTreeMap<String, AgentDefinition>>,
}

impl AgentDefinitions {
    /// 记下一次运行开始时的实例配置：保存系统提示，并载入定义新声明的技能。
    ///
    /// 普通的主会话没有系统提示，也不预载技能，不占用记录。`skills` 是技能目录；
    /// 它没有挂载时只记录系统提示。
    pub fn record(&self, context: &AgentContext, skills: Option<&SkillCatalogService>) {
        let session = context.identity.session_id.to_string();
        // 普通的主会话没有代理类型，它的 `system_prompt` 不是来自定义，不注入。
        let system_prompt = if context.agent_type.is_empty() {
            String::new()
        } else {
            super::plugin::truncate(&context.system_prompt, MAX_SYSTEM_PROMPT_CHARS)
        };
        let declared: Vec<String> = context.presenter.skills.clone().unwrap_or_default();
        if system_prompt.is_empty() && declared.is_empty() {
            return;
        }

        // 第一步：写入系统提示，取出还没有处理过的技能名称，并立刻把它们记为已处理，
        // 这样同一次实例的后续运行不会重复载入。载入要调用技能目录，所以放在锁外。
        let pending: Vec<String> = {
            let Ok(mut sessions) = self.sessions.lock() else {
                return;
            };
            // 记录的会话太多时，先清除另一个会话的记录，再取出当前的会话。
            while sessions.len() >= MAX_SESSIONS && !sessions.contains_key(&session) {
                let Some(oldest) = sessions.keys().find(|key| **key != session).cloned() else {
                    break;
                };
                sessions.remove(&oldest);
            }
            let entry = sessions.entry(session.clone()).or_default();
            entry.system_prompt = system_prompt;
            declared
                .into_iter()
                .filter(|name| entry.loaded.insert(name.clone()))
                .collect()
        };
        if pending.is_empty() {
            return;
        }
        let Some(skills) = skills else {
            return;
        };

        // 第二步：载入技能。失败的原因各不相同（名称不存在、当前不能载入），一律忽略。
        let mut loaded = Vec::new();
        for name in pending {
            if let Ok(skill) = skills.load_for_session(&name, Caller::Model, None, Some(&session))
                && !skill.content.trim().is_empty()
            {
                loaded.push(PreloadedSkill {
                    content: super::plugin::truncate(&skill.content, MAX_SKILL_CHARS),
                    name,
                });
            }
        }
        if loaded.is_empty() {
            return;
        }
        if let Ok(mut sessions) = self.sessions.lock()
            && let Some(entry) = sessions.get_mut(&session)
        {
            entry.skills.extend(loaded);
        }
    }

    /// 代理实例关闭之后清除这个会话的记录。
    pub fn forget(&self, session: &str) {
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.remove(session);
        }
    }

    /// 这个会话目前记录的内容。
    pub fn get(&self, session: &str) -> Option<AgentDefinition> {
        self.sessions
            .lock()
            .ok()
            .and_then(|sessions| sessions.get(session).cloned())
    }
}

/// 把一个会话记录的内容渲染成附件文本。没有内容时返回空串。
///
/// 技能按定义里的顺序注入；全部正文的总长度不超过 [`MAX_SKILLS_CHARS`] 个字符，
/// 超出时排在后面的技能不再注入。
pub fn render(definition: &AgentDefinition) -> String {
    let mut out = String::new();
    if !definition.system_prompt.is_empty() {
        out.push_str(ROLE_HEADER);
        out.push_str(&definition.system_prompt);
        out.push('\n');
    }
    let mut used = 0_usize;
    let mut listed = false;
    for skill in &definition.skills {
        used += skill.content.chars().count();
        if used > MAX_SKILLS_CHARS {
            break;
        }
        if !listed {
            out.push_str(SKILLS_HEADER);
            listed = true;
        }
        out.push_str(&format!("### {}\n{}\n", skill.name, skill.content));
    }
    out
}
