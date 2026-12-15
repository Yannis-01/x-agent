use agent_runtime_contracts::execution_and_scheduling::{
    AgentContext, AgentId, AgentOptions, AgentPresenter, InputOrigin, LoopOutcome, RunReport,
    UsageSummary,
};
use agent_runtime_contracts::services::execution_and_scheduling::events::RunContinuationInput;
use codeagent_plugin_execution_plans::goal::state::{Goal, GoalStatus};
use context_management_contracts::session::{
    ConversationMessage, Message, MessageBlock, MessageHead, MessageId,
};
use core_contracts::CancellationToken;
use std::sync::Arc;

/// 一个进行中的目标，`revision` 为 1，预算 1000。
pub fn sample_goal() -> Goal {
    sample_goal_with_status(GoalStatus::Active)
}

pub fn sample_goal_with_status(status: GoalStatus) -> Goal {
    Goal {
        thread_id: "s".into(),
        goal_id: "g1".into(),
        objective: "迁移到 Y".into(),
        status,
        token_budget: Some(1000),
        checkpoint_policy: None,
        tokens_used: 0,
        time_used_seconds: 0,
        turns_evaluated: 0,
        consecutive_completion_rejections: Some(0),
        consecutive_evaluation_failures: Some(0),
        latest_evaluation: None,
        created_at: 1,
        updated_at: 1,
        revision: 1,
        pause_reason: None,
        idle_rounds: 0,
    }
}

/// 一条助手文本消息，标识是 `uuid`。评估器和暂停验证器读它来构造证据。
pub fn assistant_message(uuid: &str, text: &str) -> Message {
    Message::Assistant(ConversationMessage {
        head: MessageHead {
            id: MessageId(String::new()),
            uuid: uuid.to_owned(),
            timestamp: String::new(),
            is_persist: true,
            is_mute: false,
            meta: Default::default(),
        },
        subtype: None,
        content: vec![MessageBlock::Text {
            text: text.to_owned(),
        }],
        model_response_id: None,
        usage: None,
        synthesized: false,
        is_api_error: false,
        stop_reason: None,
    })
}

/// 一组助手文本消息：`texts` 里的每一段文字一条，标识依次是 `m0`、`m1`……
///
/// 评估器和暂停验证器读这些消息来构造证据。
pub fn assistant_messages(texts: &[&str]) -> Vec<Message> {
    texts
        .iter()
        .enumerate()
        .map(|(index, text)| assistant_message(&format!("m{index}"), text))
        .collect()
}

/// 一次 Run 结束后的续推询问：会话 `s`、Run `run-1`、主会话（不是子代理会话）。
///
/// 用量是 15 个 token、1 次工具调用。`cancelled` 为真时，取消令牌在询问之前已经被取消。
pub fn input(outcome: LoopOutcome, origin: InputOrigin, cancelled: bool) -> RunContinuationInput {
    let cancellation = CancellationToken::new();
    if cancelled {
        cancellation.cancel();
    }
    RunContinuationInput {
        session_id: "s".into(),
        run_id: "run-1".into(),
        agent_context: Arc::new(AgentContext {
            identity: Default::default(),
            generation: 1,
            agent_id: AgentId::new("s"),
            parent_agent_id: None,
            agent_name: "main".into(),
            agent_type: String::new(),
            mode: None,
            agent_kind: None,
            system_prompt: String::new(),
            extras: None,
            presenter: AgentPresenter {
                tool_policy: None,
                model: None,
                ..Default::default()
            },
            source: None,
            interactive: true,
            inheritance_tree: None,
        }),
        report: RunReport {
            run_id: "run-1".into(),
            outcome,
            reply: None,
            stop_reason: None,
            turn_count: 1,
            usage: UsageSummary {
                prompt_tokens: 10,
                completion_tokens: 5,
                tool_calls: 1,
                ..Default::default()
            },
            safe_exit: true,
            errors: Vec::new(),
            first_message_id: None,
        },
        abort_requested: false,
        queued_inputs: 0,
        first_message_id: None,
        input_origin: origin,
        cancellation,
    }
}
