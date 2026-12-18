//! 用户用 `@` 指定的子代理：不经过模型，直接派发。
//!
//! TUI 在用户选中一个子代理后，往输入框里插入 `@"名称 (agent)"`，然后整条输入作为普通
//! 提示词提交。本模块让这种输入成为一次确定的调用：主会话每次开始运行之前，运行时先发出
//! `agent-runtime/agent.loop_start` 并等待订阅方完成。本插件在这个通知里读取用户这次的
//! 输入，找出其中的子代理引用，把其余的文字作为任务直接交给派发服务
//! ([`SubagentService`](subagent_contracts::SubagentService))。用户明确指定了子代理，所以
//! 派发这一步不再请求批准；子代理内部的工具调用照常审批。
//!
//! 只识别 TUI 的写法 `@"名称 (agent)"`。用户自己输入的 `@名称` 可能是在引用文件，不处理。
//!
//! 运行方式和结果的去向由派发模块决定，本模块只发起调用：
//!
//! - 同步执行时，派发调用在子代理结束后才返回，结果在本模块手里。本插件把它作为这次
//!   请求的一段附件交给模型，由模型转述给用户；同时告诉模型不要再次派发，也不要自己重做。
//! - 后台执行时，派发调用立即返回任务编号，结果由派发模块按后台任务的方式处理。模型被告知
//!   任务已经交出去，不要再次派发，也不要自己完成。
//!
//! 引用不能直接派发时（名称不存在、不能作为子代理派发、只写了引用没有任务、一次指定了
//! 多个子代理），不派发，只把情况告诉模型。
//!
//! 派发服务没有挂载时无法直接派发。这时退回到提醒模型调用派发工具 `Agent`，它的名称由
//! `subagent` 插件注册，这里只在文字里提到；那个工具改名时 [`DISPATCH_TOOL`] 要跟着改。

use agent_runtime_contracts::execution_and_scheduling::AgentContext;
use context_management_contracts::session::MessageExt as _;
use context_management_contracts::session::{Message, MessageBlock};
use core_contracts::{AgentId, SessionId};
use std::collections::BTreeMap;
use std::sync::Mutex;
use subagent_contracts::SubagentError;
use subagent_contracts::subagent::{
    BoxFuture, CallerContext, DispatchInput, DispatchResult, Subagent,
};
use subagent_management_contracts::{AgentDefinition, AgentMode, SubagentCatalogService};

/// 用户指定的子代理所在的静态附件段的名称。附件服务按名称去重，因此同一运行时内是唯一的。
pub const MENTION_SECTION_NAME: &str = "requested_subagents";

/// TUI 在选中的子代理名称后面加上的标记，完整的写法是 `@"名称 (agent)"`。
const AGENT_SUFFIX: &str = " (agent)";

/// 派发子代理的工具名称，只在无法直接派发时提醒模型调用它。
pub const DISPATCH_TOOL: &str = "Agent";

/// 转述给模型的子代理结果的最大长度（字符数）。
pub const MAX_RESULT_CHARS: usize = 12_000;

/// 任务描述的最大长度（字符数），它显示在任务列表里。
const MAX_DESCRIPTION_CHARS: usize = 80;

/// 最多记住多少个会话的直接派发记录。
const MAX_SESSIONS: usize = 256;

/// 用户这次的输入与子代理引用的关系。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Request {
    /// 输入里没有 TUI 写法的子代理引用。
    Unrelated,
    /// 应当直接派发：恰好指定了一个可以派发的子代理，并且给出了任务。
    Invoke(Invocation),
    /// 有引用，但不直接派发。
    Declined(Reason),
}

/// 应当直接派发的一次调用。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Invocation {
    /// 子代理的准确名称，派发时原样填写。
    pub name: String,
    /// 定义的描述，显示在任务列表里。
    pub description: String,
    /// 去掉引用之后的文字，是要交给子代理的任务。
    pub task: String,
}

/// 有引用却不直接派发的原因。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Reason {
    /// 名称在目录里不存在。
    Unknown(String),
    /// 名称存在，但不能作为子代理派发。
    NotDispatchable(String),
    /// 只写了引用，没有说明要让子代理做什么。
    NoTask(String),
    /// 一次指定了多个子代理。
    Multiple(Vec<String>),
}

/// 一次直接派发的结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// 子代理已经结束；`content` 是它的最终回复，`None` 表示没有输出。
    Finished {
        /// 子代理的最终回复。
        content: Option<String>,
    },
    /// 子代理在后台运行，结果由派发模块负责。
    Running {
        /// 后台任务的编号。
        task_id: String,
    },
    /// 派发没有成功；`reason` 是派发模块给出的原因。
    Failed {
        /// 派发模块给出的原因。
        reason: String,
    },
}

/// 派发服务的派发方法。单独列成一个 trait，是为了在不挂载派发插件的测试里替换它。
pub trait Dispatcher: Send + Sync {
    /// 派发一个子代理；同步执行时在子代理结束后才返回。
    fn dispatch<'a>(
        &'a self,
        input: DispatchInput,
        caller: CallerContext,
    ) -> BoxFuture<'a, Result<DispatchResult, SubagentError>>;
}

impl Dispatcher for dyn Subagent {
    fn dispatch<'a>(
        &'a self,
        input: DispatchInput,
        caller: CallerContext,
    ) -> BoxFuture<'a, Result<DispatchResult, SubagentError>> {
        Subagent::dispatch(self, input, caller)
    }
}

/// 按会话记住最近一次直接派发：它对应哪条用户消息，结果如何。
///
/// 一条用户消息只派发一次：运行时可能为同一条消息再次开始运行（例如续跑），这时从记录里
/// 看到这条消息已经处理过，就不再派发。
#[derive(Default)]
pub struct Invocations {
    sessions: Mutex<BTreeMap<String, Record>>,
}

/// 一个会话的记录。
#[derive(Clone, Debug, Eq, PartialEq)]
struct Record {
    /// 用户消息的编号。
    message: String,
    /// 子代理的名称。
    agent: String,
    /// 派发的结果。
    outcome: Outcome,
}

impl Invocations {
    /// 一个会话最近一次直接派发所对应的子代理和结果；最近一次派发不是因为消息 `message`
    /// 发起时返回 `None`。
    pub fn get(&self, session: &str, message: &str) -> Option<(String, Outcome)> {
        let sessions = self.lock();
        sessions
            .get(session)
            .filter(|record| record.message == message)
            .map(|record| (record.agent.clone(), record.outcome.clone()))
    }

    /// 记下一个会话的一次直接派发。
    pub fn record(&self, session: &str, message: &str, agent: String, outcome: Outcome) {
        let mut sessions = self.lock();
        if !sessions.contains_key(session) && sessions.len() >= MAX_SESSIONS {
            // 按键（会话编号）删除最早的一个，只为给新会话腾出位置。
            if let Some(oldest) = sessions.keys().next().cloned() {
                sessions.remove(&oldest);
            }
        }
        sessions.insert(
            session.to_owned(),
            Record {
                message: message.to_owned(),
                agent,
                outcome,
            },
        );
    }

    /// 会话结束后删除它的记录。
    pub fn forget(&self, session: &str) {
        self.lock().remove(session);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Record>> {
        // 记录只在持锁期间读写，锁里没有可以 panic 的代码； poisoned 时沿用其中的数据。
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// 判断一段输入应当怎样处理。
///
/// 目录读不出定义时，引用按名称不存在处理。
pub fn request(text: &str, catalog: &SubagentCatalogService) -> Request {
    let references = references(text);
    if references.is_empty() {
        return Request::Unrelated;
    }
    // 目录读不出定义时按空目录处理：引用仍然列出，并按名称不存在处理。
    let definitions = catalog.list().unwrap_or_default();
    let mut names = Vec::new();
    for typed in &references {
        // 大小写写错但只有一个定义与之对应时，按那个定义的准确名称处理。
        let matched = definitions
            .iter()
            .find(|definition| &definition.name == typed)
            .or_else(|| unique_ignore_case(typed, &definitions));
        match matched {
            Some(definition) => names.push((definition.name.clone(), Some(definition))),
            None => names.push((typed.clone(), None)),
        }
    }
    let first = &names[0];
    if names.len() > 1 {
        return Request::Declined(Reason::Multiple(
            names.iter().map(|(name, _)| name.clone()).collect(),
        ));
    }
    let (name, definition) = (first.0.clone(), first.1);
    let Some(definition) = definition else {
        return Request::Declined(Reason::Unknown(name));
    };
    if definition.config.mode == AgentMode::Primary {
        return Request::Declined(Reason::NotDispatchable(name));
    }
    let task = task_text(text, &references);
    if task.is_empty() {
        return Request::Declined(Reason::NoTask(name));
    }
    Request::Invoke(Invocation {
        name,
        description: crate::plugin::truncate(&definition.description, MAX_DESCRIPTION_CHARS),
        task,
    })
}

/// 主会话开始运行之前，处理用户这次输入里用 `@` 指定的子代理。
///
/// 只处理主会话：子代理的输入由模型撰写，其中的 `@` 不是用户写的。`messages` 是这个会话
/// 当前的消息。返回是否发起了派发。
pub async fn invoke_for<D: Dispatcher + ?Sized>(
    agent: &AgentContext,
    messages: &[Message],
    catalogue: &SubagentCatalogService,
    dispatcher: &D,
    invocations: &Invocations,
) -> bool {
    if agent.parent_agent_id.is_some() {
        return false;
    }
    let session = agent.identity.session_id.to_string();
    let Some((message, text)) = last_user_input(messages) else {
        return false;
    };
    // 同一条用户消息只派发一次。
    let invocation = match request(&text, catalogue) {
        Request::Invoke(invocation) if invocations.get(&session, &message).is_none() => invocation,
        _ => return false,
    };
    let name = invocation.name.clone();
    let outcome = invoke(dispatcher, &session, &invocation).await;
    invocations.record(&session, &message, name, outcome);
    true
}

/// 把任务直接交给子代理。
///
/// 发起调用的代理是会话本身的主代理，与会话控制器提交输入时的表示一致。运行方式不指定，
/// 由派发模块按定义决定。
pub async fn invoke<D: Dispatcher + ?Sized>(
    dispatcher: &D,
    session: &str,
    invocation: &Invocation,
) -> Outcome {
    let caller = CallerContext {
        session_id: SessionId::new(session),
        agent_id: AgentId::new(session),
        agent_type: None,
    };
    let input = DispatchInput {
        description: invocation.description.clone(),
        task_prompt: invocation.task.clone(),
        agent_type: Some(invocation.name.clone()),
        run_mode: None,
        ..Default::default()
    };
    match dispatcher.dispatch(input, caller).await {
        Ok(DispatchResult::Sync(result)) => Outcome::Finished {
            content: result
                .content
                .map(|content| crate::plugin::truncate(&content, MAX_RESULT_CHARS)),
        },
        Ok(DispatchResult::Background(result)) => Outcome::Running {
            task_id: result.task_id.to_string(),
        },
        Ok(_) => Outcome::Failed {
            reason: "派发模块选择了一种这里没有请求的运行方式".to_owned(),
        },
        Err(error) => Outcome::Failed {
            reason: error.to_string(),
        },
    }
}

/// 这次请求里应该注入给模型的文字：用户指定的子代理现在是什么情况。
///
/// 输入里没有子代理引用时返回空串。应当直接派发却没有记录时（派发服务没有挂载），
/// 提醒模型调用派发工具。
pub fn note(
    messages: &[Message],
    session: &str,
    catalog: &SubagentCatalogService,
    invocations: &Invocations,
) -> String {
    let Some((message, text)) = last_user_input(messages) else {
        return String::new();
    };
    match request(&text, catalog) {
        Request::Unrelated => String::new(),
        Request::Declined(reason) => decline(&reason),
        Request::Invoke(invocation) => match invocations.get(session, &message) {
            Some((agent, outcome)) if agent == invocation.name => report(&agent, &outcome),
            _ => fallback(&invocation.name),
        },
    }
}

/// 最后一条用户消息的编号和文本；没有用户消息，或者文本为空时返回 `None`。
pub fn last_user_input(messages: &[Message]) -> Option<(String, String)> {
    let message = messages
        .iter()
        .rev()
        .find(|message| matches!(message, Message::User(_)))?;
    let text: Vec<&str> = message
        .blocks()
        .iter()
        .filter_map(|block| match block {
            MessageBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let text = text.join("\n");
    let text = text.trim();
    (!text.is_empty()).then(|| (message.head().id.0.clone(), text.to_owned()))
}

/// 输入里 TUI 写法的引用，按出现顺序排列；同一个写法只保留第一个。
fn references(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut offset = 0;
    while let Some(at) = text[offset..].find("@\"") {
        let body_start = offset + at + 2;
        let Some(close) = text[body_start..].find('"') else {
            break;
        };
        offset = body_start + close + 1;
        let body = &text[body_start..body_start + close];
        if let Some(name) = body.strip_suffix(AGENT_SUFFIX).map(str::trim)
            && !name.is_empty()
            && !found.iter().any(|known: &String| known == name)
        {
            found.push(name.to_owned());
        }
    }
    found
}

/// 去掉全部引用之后的任务文字。
fn task_text(text: &str, references: &[String]) -> String {
    let mut task = text.to_owned();
    for name in references {
        // 引用整体是 `@"名称 (agent)"`。直接删除，保留它两侧原有的空白。
        let whole = format!("@\"{name}{AGENT_SUFFIX}\"");
        task = task.replace(&whole, "");
    }
    // 用户常常在引用后面紧接着写标点再写任务，去掉引用后会留下开头的标点。
    // 末尾保持原样：任务最后的句号属于用户写的内容。
    task.trim_start_matches(|character: char| {
        character.is_whitespace()
            || matches!(
                character,
                '，' | ',' | '。' | '.' | '：' | ':' | '；' | ';' | '、'
            )
    })
    .trim_end()
    .to_owned()
}

/// 只忽略大小写时与 `name` 一致的定义；这样的定义恰好有一个时才返回它。
fn unique_ignore_case<'a>(
    name: &str,
    definitions: &'a [AgentDefinition],
) -> Option<&'a AgentDefinition> {
    let mut matches = definitions
        .iter()
        .filter(|definition| definition.name.eq_ignore_ascii_case(name));
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

/// 不直接派发时告诉模型应该怎么做。
fn decline(reason: &Reason) -> String {
    match reason {
        Reason::Unknown(name) => format!(
            "用户在这条消息里用 @ 指定了子代理 `{name}`，但是没有这个名称的子代理。\
             请直接告诉用户这个名称不可用；不要换成别的子代理，也不要替用户选择别的做法。\n"
        ),
        Reason::NotDispatchable(name) => format!(
            "用户在这条消息里用 @ 指定了子代理 `{name}`，但是它不能作为子代理派发。\
             请直接告诉用户这个名称不能使用；不要换成别的子代理，也不要替用户选择别的做法。\n"
        ),
        Reason::NoTask(name) => format!(
            "用户在这条消息里用 @ 指定了子代理 `{name}`，但没有说明要它做什么。\
             请询问用户要让这个子代理做什么；在用户说明之前不要派发，也不要自己开始处理。\n"
        ),
        Reason::Multiple(names) => {
            let names: Vec<String> = names.iter().map(|name| format!("`{name}`")).collect();
            format!(
                "用户在这条消息里用 @ 指定了多个子代理：{}。\
                 请按照用户的要求，为每一项任务调用 {DISPATCH_TOOL} 工具并派发给对应的子代理；\
                 不要自己完成这些任务。\n",
                names.join("、")
            )
        }
    }
}

/// 直接派发的结果告诉模型。
fn report(agent: &str, outcome: &Outcome) -> String {
    let opening = format!(
        "用户指定的子代理。用户在这条消息里用 @ 指定了子代理 `{agent}`，程序已经把任务交给它"
    );
    match outcome {
        Outcome::Finished {
            content: Some(content),
        } => format!(
            "{opening}，它已经完成。请把下面它的结果转述给用户；\
             不要再次派发，也不要自己重做这项任务。\n<result>\n{content}\n</result>\n"
        ),
        Outcome::Finished { content: None } => format!(
            "{opening}，它已经结束，但没有产生任何输出。请把这一点告诉用户；\
             不要再次派发，也不要自己重做这项任务。\n"
        ),
        Outcome::Running { task_id } => format!(
            "{opening}，它正在后台运行（任务 `{task_id}`）。请告诉用户任务已经交给它在后台处理；\
             不要再次派发，也不要自己完成这项任务。\n"
        ),
        Outcome::Failed { reason } => format!(
            "{opening}，但是没有成功。请把下面的原因告诉用户；\
             不要换成别的子代理，也不要自己完成这项任务。\n<reason>\n{reason}\n</reason>\n"
        ),
    }
}

/// 无法直接派发时，提醒模型调用派发工具。
fn fallback(name: &str) -> String {
    format!(
        "用户指定的子代理。用户在这条消息里用 @ 指定了子代理 `{name}`，\
         这是用户的明确要求：把任务交给它完成，不是让你自己完成。\n\
         请调用 {DISPATCH_TOOL} 工具完成派发：subagent_type 填写 `{name}`，原样填写并区分大小写；\
         prompt 写用户给出的任务。不要自己完成这项任务，也不要换成别的子代理。\n"
    )
}
