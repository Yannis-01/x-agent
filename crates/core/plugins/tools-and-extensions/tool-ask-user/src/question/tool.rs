//! `AskUserQuestion` 的执行体：解析参数、校验、登记挂起、按用户答复收口。
//!
//! 执行体不直接写会话存储，也不直接发事件：前者由调用方的检查点机制负责，后者通过
//! [`QuestionPublisher`] 端口交给集成层。这样问答工具只承担“合法的表单 + 一次性的
//! 决策”这一件事。

use super::model::{
    ASK_USER_QUESTION_DESCRIPTION, ASK_USER_QUESTION_TOOL_NAME, AskUserQuestionInput,
    AskUserQuestionOutput, PendingQuestion, PendingQuestionAgent, PendingQuestionTool,
    QuestionAnswer,
};
use super::store::{PendingQuestionStore, QuestionDecision, QuestionStoreError};
use super::validate::{self, QuestionValidationError};
use serde_json::{Value, json};
use std::sync::Arc;
use thiserror::Error;
use tokio::sync::oneshot;
use tool_execution_contracts::{
    ToolBodyOutput, ToolCallContext, ToolDefinition, ToolEffect, ToolExecution, ToolExecutor,
    ToolName, ToolRawOutput, ToolResult, ToolRuntimeError,
};

/// 用户拒绝回答时给模型的原因。设计未规定原文，这里固定一句，避免同一语义出现多种说法。
pub const DECLINED_REASON: &str = "User declined to answer the questions.";

/// 等待超时给模型的原因。交互式会话不超时，只有无人值守模式会用到它。
pub const TIMEOUT_REASON: &str = "Timed out waiting for the user's answers.";

/// 提问被取消时给模型的原因。
pub const CANCELLED_REASON: &str = "The question was cancelled.";

/// 发起一次提问所需的上下文。
#[derive(Clone, Debug)]
pub struct AskRequest {
    /// 所属会话。
    pub session_id: String,
    /// 所属工作目录，事件按它过滤。
    pub directory: String,
    /// 资源所有者，HTTP 侧据此校验归属。
    pub owner_id: String,
    /// 所属轮次，用于同轮交互单例判定。
    pub turn_id: Option<String>,
    /// 触发本次提问的模型消息与工具调用。
    pub tool: Option<super::model::PendingQuestionTool>,
    /// 子代理来源，主代理为 `None`。
    pub agent: Option<super::model::PendingQuestionAgent>,
}

/// 执行体面对调用方的结果。
#[derive(Debug)]
pub enum AskUserQuestionOutcome {
    /// 提问已经登记，等待用户在 `question.reply` 或 `question.reject` 上收口。
    Waiting {
        /// 这次提问的请求 ID，也是 HTTP 答复路径里的那个参数。
        request_id: String,
        /// 终态通道；答复、拒绝或取消都会在这里交给等待方。
        decision: oneshot::Receiver<QuestionDecision>,
    },
    /// 用户已经作答，内容与元数据一起返回。
    Completed(super::model::QuestionToolResult),
    /// 用户拒绝、超时或会话中止。调用方据此合成拒绝或错误的工具结果。
    Denied {
        /// 交回模型的终态原因。
        reason: String,
    },
}

/// 问答事实的记录端口。
///
/// 这个端口记录的是问答的生命周期事实：提出、答复、拒绝。它与内存中的挂起表共同
/// 构成一次提问的完整状态，因此**记录失败必须让调用方知道**：答复在落库成功之前
/// 不会被确认，否则用户提交的答案会在一次写入失败后静默丢失，且无法重试。
pub trait QuestionPublisher: Send + Sync {
    /// 记录一次提问。失败时这次提问不会进入等待。
    fn asked(&self, pending: &PendingQuestion) -> Result<(), QuestionStoreError>;
    /// 记录一次答复。`answers` 按题目顺序排列，是 `question.replied` 事件负载的来源。
    fn replied(
        &self,
        pending: &PendingQuestion,
        answers: &[Vec<String>],
        metadata: &super::model::QuestionResultMetadata,
    ) -> Result<(), QuestionStoreError>;
    /// 记录一次拒绝、超时或中止。
    fn rejected(
        &self,
        pending: &PendingQuestion,
        reason: Option<&str>,
    ) -> Result<(), QuestionStoreError>;
}

/// 不记录任何事实的实现，用于没有接入会话存储的场景。
pub struct NoopQuestionPublisher;

impl QuestionPublisher for NoopQuestionPublisher {
    fn asked(&self, _pending: &PendingQuestion) -> Result<(), QuestionStoreError> {
        Ok(())
    }
    fn replied(
        &self,
        _pending: &PendingQuestion,
        _answers: &[Vec<String>],
        _metadata: &super::model::QuestionResultMetadata,
    ) -> Result<(), QuestionStoreError> {
        Ok(())
    }
    fn rejected(
        &self,
        _pending: &PendingQuestion,
        _reason: Option<&str>,
    ) -> Result<(), QuestionStoreError> {
        Ok(())
    }
}

/// 一次提问的归属：工作目录与资源所有者。
///
/// 两者都是宿主的部署事实，由装配方在挂载时给出，与调用上下文无关：客户端按
/// 目录收敛待答复卡片、按所有者校验归属，模型无法通过参数把它们改成别人。
/// 两项都必填：缺了任何一项，提问就会记到一个谁也查不到的归属下。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuestionOrigin {
    /// 提问所属的工作目录。
    pub directory: String,
    /// 提问所属的资源所有者，与 `GET /question` 的调用方身份一致。
    pub owner_id: String,
}

impl QuestionOrigin {
    /// 归属不完整时返回说明，装配方据此拒绝挂载而不是登记一个会生成隐形提问的工具。
    pub fn validate(&self) -> Result<(), String> {
        if self.directory.trim().is_empty() {
            return Err("question origin requires a working directory".to_owned());
        }
        if self.owner_id.trim().is_empty() {
            return Err("question origin requires an owner".to_owned());
        }
        Ok(())
    }
}

/// 面向模型的工具声明与执行入口。
pub struct AskUserQuestionTool {
    store: PendingQuestionStore,
    publisher: Arc<dyn QuestionPublisher>,
    origin: QuestionOrigin,
}

impl AskUserQuestionTool {
    /// 用挂起表、事实记录端口与提问归属装配一个执行体。
    pub fn new(
        store: PendingQuestionStore,
        publisher: Arc<dyn QuestionPublisher>,
        origin: QuestionOrigin,
    ) -> Self {
        Self {
            store,
            publisher,
            origin,
        }
    }

    /// 登记到工具运行时的定义。
    ///
    /// 上游运行时的 `ToolDefinition` 就是模型可见的全部声明：名称、描述与参数 schema。
    /// 这里把它声明为**只读**——问答不修改任何工作区内容，因此计划模式下由权限规则
    /// 自动放行（访谈正是澄清计划的手段），其余模式照常询问用户。
    ///
    /// 执行体从工具运行时的调用上下文读取会话与所有者，不信任模型参数里的任何身份
    /// 信息：模型无法替别的会话发起提问。
    pub fn definition(self: &Arc<Self>) -> Result<ToolDefinition, ToolRuntimeError> {
        let name = ToolName::new(ASK_USER_QUESTION_TOOL_NAME)?;
        let tool = self.clone();
        let executor_name = name.clone();
        let executor: ToolExecutor = Arc::new(move |execution: ToolExecution| {
            let tool = tool.clone();
            let name = executor_name.clone();
            let run: tool_execution_contracts::ToolRuntimeFuture<'static, ToolBodyOutput> =
                Box::pin(async move { tool.execute(name, execution).await });
            run
        });
        Ok(ToolDefinition::new(
            name,
            ASK_USER_QUESTION_DESCRIPTION,
            Self::input_schema(),
            Vec::new(),
            // 设计声明本工具 concurrency_safe = true：等待用户作答不独占执行名额，
            // 否则一次提问会把同一运行时里的其他工具调用全部挡住。
            Some(Arc::new(|_arguments: &Value| {
                Ok(tool_execution_contracts::ToolExecutionMode::Parallel)
            })),
            executor,
            // 执行体的原始输出有两种：`answered` 是用户已作答的正常结果，`error` 是
            // 同轮单例拦截合成的错误结果。前者投影成设计规定的输出结构（questions /
            // answers / annotations）并渲染为答案回填块；后者标记为业务错误，界面据此
            // 隐藏卡片，而模型仍能看到拦截原因。
            Arc::new(|raw: &ToolRawOutput| {
                if let Some(error) = raw.value().get("error") {
                    return Ok(ToolResult {
                        content: error.to_string(),
                        structured: Some(error.clone()),
                        is_error: true,
                        truncated: false,
                    });
                }
                let invalid = |error: serde_json::Error| ToolRuntimeError::Execution {
                    detail: error.to_string(),
                };
                let output: AskUserQuestionOutput =
                    serde_json::from_value(raw.value()["answered"].clone()).map_err(invalid)?;
                Ok(ToolResult {
                    content: output.render(),
                    structured: Some(serde_json::to_value(&output).map_err(invalid)?),
                    is_error: false,
                    truncated: false,
                })
            }),
        )?
        .with_effect(ToolEffect::ReadOnly))
    }

    /// 工具运行时调用入口：解析参数、校验、登记挂起，然后等待用户答复。
    ///
    /// 校验先于任何可见副作用：不合法时既不登记，也不发 `question.asked`。
    async fn execute(
        &self,
        name: ToolName,
        execution: ToolExecution,
    ) -> Result<ToolBodyOutput, ToolRuntimeError> {
        let context = execution.prepared().context();
        let Some(request) = ask_request(context, &self.origin) else {
            return Err(ToolRuntimeError::Unavailable);
        };
        let arguments = execution.prepared().effective_arguments();
        let input: AskUserQuestionInput =
            serde_json::from_value(arguments.clone()).map_err(|error| {
                ToolRuntimeError::InvalidInput {
                    name: name.clone(),
                    detail: error.to_string(),
                }
            })?;
        if let Err(error) = validate::validate(&input) {
            return Err(ToolRuntimeError::InvalidInput {
                name,
                detail: error.to_string(),
            });
        }

        let pending = PendingQuestion {
            id: new_request_id(),
            session_id: request.session_id,
            directory: request.directory,
            owner_id: request.owner_id,
            questions: input.questions,
            tool: Some(PendingQuestionTool {
                message_id: context.request().request_id.to_string(),
                call_id: execution.prepared().call().call_id.to_string(),
            }),
            agent: request.agent,
            turn_id: request.turn_id,
        };

        let registered = match self.store.register(pending) {
            Ok(registered) => registered,
            // 同轮已有交互式工具占用名额：合成带元信息标记的错误结果。它是正常的
            // 工具结果而不是执行异常——模型能看到原因并据此合并提问，工具调用与
            // 结果的配对也得以保留，绝不静默丢弃。
            Err(QuestionStoreError::TurnInteractionExists { turn_id }) => {
                return Ok(ToolBodyOutput::Produced(ToolRawOutput::new(json!({
                    "error": {
                        "code": "interactive_tool_limit",
                        "message": format!(
                            "Only one interactive tool call per turn is allowed; merge the \
                             questions into one {ASK_USER_QUESTION_TOOL_NAME} call or ask in a \
                             later turn."
                        ),
                        "turn_id": turn_id,
                    },
                }))));
            }
            Err(error) => {
                return Err(ToolRuntimeError::Execution {
                    detail: error.to_string(),
                });
            }
        };
        // 先把提问标记为“等待用户”，再写入提问事实。提问事件与事实在同一个事务
        // 里提交，客户端收到事件时这条提问一定已经可以答复；如果把标记放在写入
        // 之后，事件先于标记到达的答复会被误判为“找不到”。
        // 写入失败时撤回登记：这次提问不进入等待，本轮的交互名额随之释放。
        // 登记已经不在了（插件退役或所属会话在登记期间被删除）就直接收尾，
        // 不再写入没人等待的提问事实。
        if !self.store.mark_recorded(&registered.question.id) {
            return Err(ToolRuntimeError::Cancelled);
        }
        if let Err(error) = self.publisher.asked(&registered.question) {
            let _ = self.store.settle(
                &registered.question.id,
                QuestionDecision::rejected(CANCELLED_REASON),
            );
            return Err(ToolRuntimeError::Execution {
                detail: error.to_string(),
            });
        }

        // 等待用户在 question.reply / question.reject 上收口。
        match registered.decision.await {
            Ok(QuestionDecision::Replied { result }) => {
                Ok(ToolBodyOutput::Produced(ToolRawOutput::new(json!({
                    "answered": serde_json::to_value(&result.content).unwrap_or(Value::Null),
                }))))
            }
            Ok(QuestionDecision::Rejected { reason }) => Ok(ToolBodyOutput::Denied {
                reason,
                code: Some("user_declined".to_owned()),
            }),
            // 作答等待被取消或中断：以错误结束，工具调用与结果的配对由运行时保留。
            // 作答等待被取消或中断：以错误结束，工具调用与结果的配对由运行时保留。
            Err(_) => Err(ToolRuntimeError::Cancelled),
        }
    }

    /// 单次调用的参数 schema。
    ///
    /// 顶层与题目都是封闭对象：模型多写字段会被直接拒绝，而不是被静默忽略。
    pub fn input_schema() -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["questions"],
            "properties": {
                "questions": {
                    "type": "array",
                    "minItems": super::model::MIN_QUESTIONS,
                    "maxItems": super::model::MAX_QUESTIONS,
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["question", "header", "options"],
                        "properties": {
                            "question": {"type": "string", "minLength": 1},
                            "header": {"type": "string", "minLength": 1},
                            "multiSelect": {"type": "boolean"},
                            "preview": {"type": "string"},
                            "options": {
                                "type": "array",
                                "minItems": 1,
                                "items": {
                                    "type": "object",
                                    "additionalProperties": false,
                                    "required": ["label", "description"],
                                    "properties": {
                                        "label": {"type": "string", "minLength": 1},
                                        "description": {"type": "string"},
                                        "preview": {"type": "string"}
                                    }
                                }
                            }
                        }
                    }
                }
            }
        })
    }

    /// 解析并校验模型参数，成功后登记挂起，等待用户答复。
    ///
    /// 校验先于任何可见副作用：不合法时既不登记，也不发 `question.asked`。
    pub fn ask(
        &self,
        arguments: &str,
        request: AskRequest,
    ) -> Result<AskUserQuestionOutcome, QuestionToolError> {
        let input: AskUserQuestionInput =
            serde_json::from_str(arguments).map_err(QuestionToolError::Malformed)?;
        validate::validate(&input).map_err(QuestionToolError::Invalid)?;

        let pending = PendingQuestion {
            id: new_request_id(),
            session_id: request.session_id,
            directory: request.directory,
            owner_id: request.owner_id,
            questions: input.questions,
            tool: request.tool,
            agent: request.agent,
            turn_id: request.turn_id,
        };

        // 先登记到挂起表以占用本轮名额，标记为“等待用户”后再写入提问事实：提问
        // 事件与事实同事务提交，客户端收到事件时这条提问一定可以答复。写入失败时
        // 立即撤回登记，这次提问不进入等待。
        let registered = self
            .store
            .register(pending)
            .map_err(QuestionToolError::Store)?;
        // 登记已经不在了：插件已退役或所属会话在登记期间被删除，不再写入提问事实。
        if !self.store.mark_recorded(&registered.question.id) {
            return Err(QuestionToolError::Store(QuestionStoreError::SessionClosed));
        }
        if let Err(error) = self.publisher.asked(&registered.question) {
            let _ = self.store.settle(
                &registered.question.id,
                QuestionDecision::rejected(CANCELLED_REASON),
            );
            return Err(QuestionToolError::Store(error));
        }
        Ok(AskUserQuestionOutcome::Waiting {
            request_id: registered.question.id,
            decision: registered.decision,
        })
    }

    /// 登记并等待用户答复，对应设计里的 `askAndWait`。
    ///
    /// 调用方若使用检查点暂停，应在拿到 [`AskUserQuestionOutcome::Waiting`] 后自行
    /// 保存检查点；这个便捷入口只适合不需要跨进程恢复的调用路径。
    pub async fn ask_and_wait(
        &self,
        arguments: &str,
        request: AskRequest,
    ) -> Result<AskUserQuestionOutcome, QuestionToolError> {
        match self.ask(arguments, request)? {
            AskUserQuestionOutcome::Waiting { decision, .. } => Ok(finish(decision.await)),
            settled => Ok(settled),
        }
    }

    /// 用户提交答案。题目顺序与答案顺序一一对应。
    ///
    /// 提交分三步：先把提问标记为“终态写入中”，再落库，最后把答案交给等待方并移出
    /// 挂起表。标记之后并发的会话删除不会再把这条提问当作未答复清掉，已经落库的
    /// 答复因此一定能交付给等待方。
    ///
    /// 落库失败时按原因区分：真正的存储故障会撤销标记，提问仍然挂着，用户可以重试；
    /// 若存储层报告提问已结束（例如所属会话在标记之后被删除），数据库已经为它定了
    /// 终局，此时直接把它移出挂起表并通知等待方——再重试也不会成功。
    pub fn reply(
        &self,
        request_id: &str,
        answers: Vec<QuestionAnswer>,
    ) -> Result<super::model::QuestionToolResult, QuestionToolError> {
        let pending = self
            .store
            .begin_settle(request_id)
            .map_err(QuestionToolError::Store)?;
        let settled = self.settle_reply(&pending, answers);
        if let Err(error) = &settled {
            self.recover_failed_settle(request_id, error);
        }
        settled
    }

    /// 一次提交失败后的收尾。
    fn recover_failed_settle(&self, request_id: &str, error: &QuestionToolError) {
        match error {
            // 存储层已结束这条提问：它不会再等到答复，按取消收口并唤醒等待方。
            QuestionToolError::Store(QuestionStoreError::NotFound) => {
                let _ = self
                    .store
                    .settle(request_id, QuestionDecision::rejected(CANCELLED_REASON));
            }
            // 其余原因（存储故障、答案数量不符）下提问仍然有效，撤销标记以便重试。
            _ => self.store.abort_settle(request_id),
        }
    }

    fn settle_reply(
        &self,
        pending: &PendingQuestion,
        answers: Vec<QuestionAnswer>,
    ) -> Result<super::model::QuestionToolResult, QuestionToolError> {
        let request_id = pending.id.as_str();
        if answers.len() != pending.questions.len() {
            return Err(QuestionToolError::AnswerCount {
                expected: pending.questions.len(),
                actual: answers.len(),
            });
        }
        let result = super::model::QuestionToolResult::assemble(&pending.questions, &answers);
        // 事件负载按契约是逐题的字符串数组：多选为多个元素，自由文本作为其中一个元素。
        let wire_answers: Vec<Vec<String>> = answers.iter().map(QuestionAnswer::wire).collect();
        self.publisher
            .replied(pending, &wire_answers, &result.metadata)
            .map_err(QuestionToolError::Store)?;
        self.store
            .settle(
                request_id,
                QuestionDecision::Replied {
                    result: result.clone(),
                },
            )
            .map_err(QuestionToolError::Store)?;
        Ok(result)
    }

    /// 用户拒绝回答。与答复一样：先标记写入中，记录事实后再收口挂起表；
    /// 记录失败时同样按原因区分是可重试的故障，还是存储层已经结束了这条提问。
    pub fn reject(&self, request_id: &str, reason: Option<&str>) -> Result<(), QuestionToolError> {
        let pending = self
            .store
            .begin_settle(request_id)
            .map_err(QuestionToolError::Store)?;
        if let Err(error) = self.publisher.rejected(&pending, reason) {
            self.recover_failed_settle(request_id, &QuestionToolError::Store(error.clone()));
            return Err(QuestionToolError::Store(error));
        }
        self.store
            .settle(
                request_id,
                QuestionDecision::rejected(reason.unwrap_or(DECLINED_REASON)),
            )
            .map_err(QuestionToolError::Store)?;
        Ok(())
    }

    /// 会话中止时，把该会话的全部挂起提问按拒绝收口并记录事实。
    ///
    /// 等待方无论如何都会被唤醒；某一条拒绝事实写不进去时不中断其余提问的收口，
    /// 不让一次写入失败把整个会话的中止卡住。
    pub fn reject_session(&self, session_id: &str, reason: &str) {
        for pending in self.store.reject_session(session_id, reason) {
            let _ = self.publisher.rejected(&pending, Some(reason));
        }
    }

    /// 会话已被删除：只唤醒仍在等待的调用方并清空挂起表。
    ///
    /// 拒绝事实已经由删除事务写入，这里不再重复记录；调用方得到“已取消”，
    /// 客户端的挂起列表里也不会再出现已删除会话的提问。
    pub fn forget_session(&self, session_id: &str) {
        self.store.reject_session(session_id, CANCELLED_REASON);
    }

    /// 挂起表只读访问，供 HTTP 列表使用。
    pub fn store(&self) -> &PendingQuestionStore {
        &self.store
    }
}

/// 等待结果转成工具结果。
///
/// 会话中止、超时与通道丢弃都走拒绝分支：模型得到一段可读的原因，而不是一个
/// 悬空的工具调用。
pub fn finish(
    decision: Result<QuestionDecision, oneshot::error::RecvError>,
) -> AskUserQuestionOutcome {
    match decision {
        Ok(QuestionDecision::Replied { result }) => AskUserQuestionOutcome::Completed(result),
        Ok(QuestionDecision::Rejected { reason }) => AskUserQuestionOutcome::Denied { reason },
        // 发送端被丢弃说明登记表已经不再持有这次提问（进程收口或会话销毁）。
        Err(_) => AskUserQuestionOutcome::Denied {
            reason: CANCELLED_REASON.to_owned(),
        },
    }
}

/// 执行体错误。文案直接进入模型可见的工具结果。
#[derive(Debug, Error)]
pub enum QuestionToolError {
    /// 参数不是合法 JSON 或形状不符。
    #[error("AskUserQuestion 的参数不是合法的问答表单")]
    Malformed(#[source] serde_json::Error),
    /// 表单不满足设计约束。
    #[error("{0}")]
    Invalid(#[from] QuestionValidationError),
    /// 登记表拒绝。
    #[error("{0}")]
    Store(#[from] QuestionStoreError),
    /// 答复数量与题目数量不一致。
    #[error("answers 数量须与 questions 一致：期望 {expected} 组，实际 {actual} 组")]
    AnswerCount {
        /// 题目数量。
        expected: usize,
        /// 提交的答案组数。
        actual: usize,
    },
}

/// 生成一次问答请求 ID。
///
/// 与审批 ID 使用同一套随机源和前缀风格，便于日志与客户端区分来源。
fn new_request_id() -> String {
    let mut nonce = [0_u8; 16];
    if getrandom::fill(&mut nonce).is_err() {
        // 随机源不可用时退化为单调计数器，宁可降低不可猜测性也不让提问失败。
        use std::sync::atomic::{AtomicU64, Ordering};
        static FALLBACK: AtomicU64 = AtomicU64::new(1);
        return format!(
            "question-turn-{:032x}",
            FALLBACK.fetch_add(1, Ordering::Relaxed)
        );
    }
    format!("question-turn-{}", hex::encode(nonce))
}

/// 该题的取值域：所有候选项 label。
pub fn option_labels(question: &super::model::Question) -> impl Iterator<Item = &str> {
    question.options.iter().map(|option| option.label.as_str())
}

/// 从工具运行时的调用上下文推导发起提问所需的身份信息。
///
/// 会话取自运行时验证过的上下文，绝不取自模型参数：模型无法伪造别人的会话来
/// 提问。工作目录与所有者来自装配方给定的 [`QuestionOrigin`]：调用上下文里的
/// `subject_id` 是发起调用的插件，`workspace_id` 是工作区标识，都不是资源所有者
/// 或工作目录。没有会话的调用无处展示问答卡片，按不可用处理。
fn ask_request(context: &ToolCallContext, origin: &QuestionOrigin) -> Option<AskRequest> {
    let request = context.request();
    let caller = context.access().caller();
    let session_id = request.session_id.as_ref()?.as_str().to_owned();
    // 子代理提问时带上来源，客户端据此走非模态的横幅而不是主对话框。主代理没有
    // 来源：v2 Loop 用会话 ID 作为调用方 agent_id，与子代理 ID 无法区分，所以只有
    // 调用方 agent_id 与会话 ID 不同时才视为子代理。
    let caller_agent = caller.agent_id().as_str();
    let agent =
        (!caller_agent.is_empty() && caller_agent != session_id).then(|| PendingQuestionAgent {
            id: caller_agent.to_owned(),
            name: None,
            color: None,
        });
    Some(AskRequest {
        session_id,
        directory: origin.directory.clone(),
        owner_id: origin.owner_id.clone(),
        turn_id: request.turn_id.as_ref().map(|id| id.as_str().to_owned()),
        tool: None,
        agent,
    })
}

/// 把 HTTP/事件契约的 `string[][]` 投影成逐题回答。
///
/// 外层数组必须与题目一一对应：命中候选项 label 的值计入 `selected`，其余视为
/// 用户自由输入；跳过该题得到两个空字段，它在结果里仍然占一位。
///
/// 数量不一致时直接报错而不是截断——截断会让“多传几组答案”的请求静默通过。
pub fn project_wire_answers(
    questions: &[super::model::Question],
    answers: &[Vec<String>],
) -> Result<Vec<QuestionAnswer>, QuestionToolError> {
    if answers.len() != questions.len() {
        return Err(QuestionToolError::AnswerCount {
            expected: questions.len(),
            actual: answers.len(),
        });
    }
    Ok(questions
        .iter()
        .zip(answers)
        .map(|(question, values)| {
            let labels = option_labels(question).collect::<Vec<_>>();
            let (selected, custom): (Vec<_>, Vec<_>) = values
                .iter()
                .cloned()
                .partition(|value| labels.contains(&value.as_str()));
            QuestionAnswer {
                selected,
                custom: custom.into_iter().next(),
            }
        })
        .collect())
}

#[cfg(test)]
#[path = "../../tests/unit/question/tool/tests.rs"]
mod tests;
