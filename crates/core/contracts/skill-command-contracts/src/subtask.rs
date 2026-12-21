//! `context: fork`：把技能或命令的正文交给一个独立的子代理执行，结束后把结果
//! 送回会话。
//!
//! 用户输入 `/名称` 调用文件头写了 `context: fork` 的技能或命令时，正文不作为
//! 当前会话的输入提交，而是通过子代理派发模块发布的
//! `SubagentService` 交给一个后台子代理执行；`agent` 字段指定子代理的
//! 类型，没有写时使用通用子代理。子代理结束后，由这里等它结束，再把结果作为
//! 一条新的输入交给会话的对话运行时，主对话据此继续。
//!
//! 这里采用后台方式：调用立即返回，不等待子代理结束。派发模块在没有后台执行
//! 能力时会改为同步执行，这时结果在调用返回之前就已经送回会话。
//!
//! 派发要求调用方是一个已经受理的会话。调用没有会话时，调用方退回到在当前
//! 对话中执行，见 [`execute`]。
//!
//! 结果送回会话的做法与会话控制器提交用户输入时相同：直接交给对话运行时。
//! 斜杠命令接口使用的提交入口只对斜杠命令插件可见，别的插件取不到。

use agent_runtime_contracts::AgentRuntimeService;
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{Context, ServiceVisibility};
use core_contracts::{AgentId, SessionId};
use std::{future::Future, pin::Pin, sync::Arc};
use subagent_contracts::SubagentService;
use subagent_contracts::subagent::{
    CallerContext, DispatchInput, DispatchResult, RunMode, SubagentStatus,
};
use tokio::runtime::Handle;

/// 一段要在独立的子代理中执行的正文。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Subtask {
    /// 技能或命令的名称，用在给用户的说明里。
    pub name: String,
    /// 一句话的说明，显示在任务列表里。
    pub description: String,
    /// 要执行的全部正文。
    pub prompt: String,
    /// 子代理的类型；`None` 表示通用子代理。
    pub agent_type: Option<String>,
    /// Explicit model override from the skill or command frontmatter.
    pub model: Option<String>,
}

/// 正文交出去之后的情况。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Handover {
    /// 已交给后台子代理；它结束后，结果会提交回会话。
    Started {
        /// 子代理的标识。
        agent_id: String,
    },
    /// 子代理已经执行完毕，结果已经提交回会话。
    Finished,
}

/// 无法把正文交给子代理的原因。
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SubtaskError {
    /// 子代理派发模块或它依赖的运行环境不可用。
    #[error("the subagent dispatch service is unavailable: {0}")]
    Unavailable(String),
    /// 派发模块拒绝或无法完成这次派发。
    #[error("the subagent could not be started: {0}")]
    Rejected(String),
}

/// 把一段正文交给子代理执行，并在它结束后把结果送回会话。
///
/// 技能和命令的斜杠命令通过它执行 `context: fork`；测试里用替身代替。
pub trait SubtaskRunner: Send + Sync + 'static {
    /// 在会话 `session_id` 里执行 `task`。
    fn run<'a>(
        &'a self,
        session_id: &'a str,
        task: Subtask,
    ) -> Pin<Box<dyn Future<Output = Result<Handover, SubtaskError>> + Send + 'a>>;
}

/// 正文怎样执行。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Execution {
    /// 在当前对话中提交这段正文。
    Inline(String),
    /// 已经交给子代理，或者交出去失败了；这是给用户看的说明，不提交给模型。
    HandedOver(String),
}

/// 一次调用里与 `context: fork` 有关的信息。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ForkCall<'a> {
    /// 文件头的 `context` 是否写成了 `fork`。
    pub fork: bool,
    /// “技能”或“命令”，用在说明里。
    pub kind: &'a str,
    /// 技能或命令的名称。
    pub name: &'a str,
    /// 文件头里的描述，显示在子代理的任务列表里。
    pub description: &'a str,
    /// 文件头的 `agent`；没有写时为 `None`，表示通用子代理。
    pub agent_type: Option<&'a str>,
    /// 文件头的 `model`；没有写时沿用 agent 定义或父会话选择。
    pub model: Option<&'a str>,
}

/// 按文件头的 `context` 字段决定正文 `content` 怎样执行。
///
/// `fork` 为假，或者调用没有会话而无法派发时，正文在当前对话中执行；后一种
/// 情况会在正文前面加一句说明。
pub async fn execute(
    runner: Option<&dyn SubtaskRunner>,
    session_id: Option<&str>,
    call: ForkCall<'_>,
    content: String,
) -> Execution {
    if !call.fork {
        return Execution::Inline(content);
    }
    let (Some(runner), Some(session_id)) = (runner, session_id) else {
        return Execution::Inline(format!(
            "（说明：这个{}设置为由子代理执行，但这次调用没有对应的会话，改为在当前对话中执行。）\n\n{content}",
            call.kind
        ));
    };
    let task = Subtask {
        name: call.name.to_owned(),
        description: call.description.to_owned(),
        prompt: content,
        agent_type: call.agent_type.map(str::to_owned),
        model: call.model.map(str::to_owned),
    };
    match runner.run(session_id, task).await {
        Ok(Handover::Started { .. }) => Execution::HandedOver(format!(
            "“{}”已交给子代理在后台执行，完成后结果会回到这个会话。",
            call.name
        )),
        Ok(Handover::Finished) => Execution::HandedOver(format!(
            "子代理已经执行完“{}”，结果已经提交到这个会话。",
            call.name
        )),
        Err(error) => {
            Execution::HandedOver(format!("无法把“{}”交给子代理执行：{error}。", call.name))
        }
    }
}

/// 通过子代理派发模块执行子任务，并负责把结果送回会话。
pub struct BackgroundSubtasks {
    context: Context,
}

impl BackgroundSubtasks {
    /// `context` 用来在调用时查找子代理派发模块和对话运行时；它们都晚于技能
    /// 和命令的插件发布，所以每次调用时再查找。
    pub fn new(context: Context) -> Self {
        Self { context }
    }
}

impl SubtaskRunner for BackgroundSubtasks {
    fn run<'a>(
        &'a self,
        session_id: &'a str,
        task: Subtask,
    ) -> Pin<Box<dyn Future<Output = Result<Handover, SubtaskError>> + Send + 'a>> {
        Box::pin(async move {
            let service = coordination(&self.context).ok_or_else(|| {
                SubtaskError::Unavailable("the subagent dispatch plugin is not mounted".to_owned())
            })?;
            if Handle::try_current().is_err() {
                return Err(SubtaskError::Unavailable(
                    "no async runtime is available to wait for the subagent".to_owned(),
                ));
            }
            let session = SessionId::new(session_id);
            let caller = CallerContext {
                session_id: session.clone(),
                // 主会话里发起调用的代理，按会话控制器的做法用会话标识表示。
                agent_id: AgentId::new(session_id),
                agent_type: None,
            };
            let input = DispatchInput {
                description: task.description.clone(),
                task_prompt: task.prompt,
                agent_type: task.agent_type,
                model: task.model,
                run_mode: Some(RunMode::Background),
                ..Default::default()
            };
            match service.subagent.dispatch(input, caller).await {
                Ok(DispatchResult::Background(result)) => {
                    let agent_id = result.agent_id;
                    let context = self.context.clone();
                    let waiting_for = agent_id.clone();
                    let name = task.name;
                    // 等待子代理结束可能要很久，放在后台进行，不拖住这次调用。
                    tokio::spawn(async move {
                        let report = wait_for(&context, &session, &waiting_for).await;
                        deliver(&context, &session, &name, report).await;
                    });
                    Ok(Handover::Started {
                        agent_id: agent_id.to_string(),
                    })
                }
                // 没有后台执行能力时，派发模块改为同步执行：结果已经在手上。
                Ok(DispatchResult::Sync(result)) => {
                    let report = Report {
                        completed: true,
                        summary: result.content,
                    };
                    deliver(&self.context, &session, &task.name, Some(report)).await;
                    Ok(Handover::Finished)
                }
                Ok(_) => Err(SubtaskError::Rejected(
                    "the dispatch service chose an unexpected way of running".to_owned(),
                )),
                Err(error) => Err(SubtaskError::Rejected(error.to_string())),
            }
        })
    }
}

/// 子代理的结局，整理成提交结果时需要的形式。
struct Report {
    completed: bool,
    summary: Option<String>,
}

/// 等待一个子代理结束。无法得知它的结局时返回 `None`。
async fn wait_for(context: &Context, session: &SessionId, agent_id: &AgentId) -> Option<Report> {
    let service = coordination(context)?;
    match service
        .subagent
        .wait_subagents(session, std::slice::from_ref(agent_id), None)
        .await
    {
        Ok(results) => results.into_iter().next().map(|result| Report {
            completed: result.status == SubagentStatus::Completed,
            summary: result.summary,
        }),
        Err(error) => {
            tracing::warn!(
                error = ?error,
                "waiting for the subagent of a skill or command failed"
            );
            None
        }
    }
}

/// 把子代理的结局作为一条新的输入交给会话。`report` 为 `None` 表示无法得知
/// 它的结局。
async fn deliver(context: &Context, session: &SessionId, name: &str, report: Option<Report>) {
    let Some(runtime) = context
        .reflect()
        .get::<AgentRuntimeService>(ServiceVisibility::Published)
        .ok()
        .flatten()
    else {
        tracing::warn!(
            "the conversation runtime is not available; the result of a subagent was not delivered"
        );
        return;
    };
    let input = match report {
        Some(Report {
            completed: true,
            summary,
        }) => format!(
            "子代理已经完成“{name}”，它的结果如下。请根据这个结果继续回应用户。\n\n{}",
            summary.unwrap_or_default()
        ),
        Some(Report { summary, .. }) => format!(
            "子代理执行“{name}”时没有完成{}。请把这个情况告诉用户。",
            summary
                .filter(|summary| !summary.trim().is_empty())
                .map(|summary| format!("，说明是：{summary}"))
                .unwrap_or_default()
        ),
        None => format!("无法得知子代理执行“{name}”的结果。请把这个情况告诉用户。"),
    };
    // 与会话控制器提交普通输入时的配置相同，这样复用的是会话现有的代理实例。
    // 运行时使用的代理标识是它自己定义的类型，与会话控制器提交输入时的取值相同。
    let options = agent_runtime_contracts::execution_and_scheduling::AgentOptions::new(
        agent_runtime_contracts::execution_and_scheduling::AgentId::new(session.to_string()),
        "main",
    );
    let request = agent_runtime_contracts::execution_and_scheduling::RunAgentRequest::new(
        session.clone(),
        agent_runtime_contracts::execution_and_scheduling::Prompt::text(input),
        options,
    );
    if let Err(error) = runtime.api.run_agent(request).await {
        tracing::warn!(
            error = ?error,
            "the result of a subagent was refused by the conversation runtime"
        );
    }
}

/// 子代理派发模块发布的服务；它没有挂载时为 `None`。
fn coordination(context: &Context) -> Option<Arc<SubagentService>> {
    context
        .reflect()
        .get::<SubagentService>(ServiceVisibility::Published)
        .ok()
        .flatten()
}
