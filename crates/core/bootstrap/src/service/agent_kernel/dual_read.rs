//! 双读核对工具（PR-7，adapters_and_migration.md 8.2 第 3 步）。
//!
//! 对同一逻辑输入，比较 v2（旧权威）与 AgentKernel（新链）的只读投影：
//! 身份、结果、终态、忙闲与绑定按同一语义类别核对；字段顺序等无意义差异
//! 不视为不一致。任何身份／结果／终态／绑定差异都登记为缺口并阻止切流。
//!
//! 本模块是纯比较器：不驱动任何执行，不发起模型请求或工具调用。两侧 Run
//! 由一致性驱动器在隔离装配中分别执行（v2 经真实 Runtime＋脚本模型，kernel
//! 经真实宿主适配＋脚本 ModelPort），比较器只消费其只读投影与身份登记。
//! 报告只含类别、标识与摘要，不含提示词、模型正文或工具内容。

use agent_runtime_contracts::execution_and_scheduling::{
    LoopOutcome, StopReason, VisibilityStatus,
};
use codeagent_plugin_agent_kernel::digest;
use core_contracts::agent_kernel::{Digest, RunTerminal};
use core_contracts::{SessionId, TurnId};
use serde::Serialize;

use super::host_adapter::{HostAdapterError, IdentityMap};

/// 归一化终态类别：旧／新终态在同一语义类别下比较。
///
/// v2 `Stopped` 且停止原因属于预算类时归一为 BudgetExceeded；其余 Stopped
/// 没有内核等价终态，保留独立类别并在出现时按差异登记（待设计裁决）。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalCategory {
    /// 自然完成。
    Completed,
    /// 外部中断／取消。
    Cancelled,
    /// 执行失败。
    Failed,
    /// 预算边界终止。
    BudgetExceeded,
    /// 非预算停止（仅 v2 侧可能出现；内核无等价终态）。
    Stopped,
}

/// v2 LoopOutcome＋StopReason → 归一化终态。
pub fn terminal_from_v2(
    outcome: LoopOutcome,
    stop_reason: Option<&StopReason>,
) -> TerminalCategory {
    match outcome {
        LoopOutcome::Completed => TerminalCategory::Completed,
        LoopOutcome::Interrupted => TerminalCategory::Cancelled,
        LoopOutcome::Failed => TerminalCategory::Failed,
        LoopOutcome::Stopped => match stop_reason {
            Some(
                StopReason::MaxTurns
                | StopReason::MaxTokens
                | StopReason::MaxToolCalls
                | StopReason::MaxContinuations
                | StopReason::UnknownUsage
                | StopReason::ContextLimitReached,
            ) => TerminalCategory::BudgetExceeded,
            _ => TerminalCategory::Stopped,
        },
    }
}

/// 内核 RunTerminal → 归一化终态。
pub fn terminal_from_kernel(terminal: RunTerminal) -> TerminalCategory {
    match terminal {
        RunTerminal::Completed => TerminalCategory::Completed,
        RunTerminal::Cancelled => TerminalCategory::Cancelled,
        RunTerminal::Failed => TerminalCategory::Failed,
        RunTerminal::BudgetExceeded => TerminalCategory::BudgetExceeded,
    }
}

/// 回复正文摘要：报告与比较只携带摘要，不携带正文。
pub fn reply_digest(text: &str) -> String {
    digest::sha256_hex(text.as_bytes())
}

/// v2 侧一次执行的只读投影。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct LegacyRunProjection {
    /// 会话标识。
    pub session_id: String,
    /// v2 提交标识。
    pub submission_id: String,
    /// v2 Run 标识（排队结算时为空）。
    pub run_id: Option<String>,
    /// 回复正文摘要；无回复时为空。
    pub reply_digest: Option<String>,
    /// 归一化终态。
    pub terminal: TerminalCategory,
    /// 观测时刻的忙闲类别。
    pub visibility: VisibilityStatus,
}

/// kernel 侧一次执行的只读投影。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct KernelRunProjection {
    /// 目标 Turn。
    pub turn_id: String,
    /// 目标 Run。
    pub run_id: String,
    /// 幂等操作身份。
    pub operation_id: String,
    /// 冻结绑定摘要。
    pub binding_digest: String,
    /// 已提交回复正文摘要；无回复时为空。
    pub reply_digest: Option<String>,
    /// 归一化终态。
    pub terminal: TerminalCategory,
    /// 观测时刻的忙闲类别。
    pub visibility: VisibilityStatus,
}

/// 一条核对结论。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DualReadCheck {
    /// 语义类别（identity.session_turn／result.reply／terminal 等）。
    pub category: String,
    /// 该类别是否一致。
    pub matched: bool,
}

/// 一处不一致：只记录类别与可核对标识／摘要，不记录正文。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DualReadMismatch {
    /// 语义类别。
    pub category: String,
    /// 旧侧取值（类别名、摘要或 linked／missing）。
    pub legacy: String,
    /// 新侧取值。
    pub kernel: String,
}

/// 双读报告：切流前的一致性证据。任一不一致都阻止切流。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DualReadReport {
    /// 报告 schema 版本。
    pub schema_version: u32,
    /// 被核对的会话。
    pub session_id: String,
    /// 被核对的输入身份键。
    pub prompt_key: String,
    /// 全部类别一致。
    pub consistent: bool,
    /// 存在不一致即阻止切流（双读不得作为选新依据）。
    pub cutover_blocked: bool,
    /// 逐类别结论。
    pub checks: Vec<DualReadCheck>,
    /// 不一致明细。
    pub mismatches: Vec<DualReadMismatch>,
}

/// 比较器输入：两侧投影＋身份登记＋冻结绑定期望。
pub struct DualReadInput<'a> {
    /// v2 投影。
    pub legacy: &'a LegacyRunProjection,
    /// kernel 投影。
    pub kernel: &'a KernelRunProjection,
    /// 身份登记簿。
    pub identity: &'a IdentityMap,
    /// 被核对会话。
    pub session_id: &'a SessionId,
    /// 被核对输入身份键。
    pub prompt_key: &'a str,
    /// 接纳时冻结的绑定摘要期望值。
    pub expected_binding_digest: &'a Digest,
}

fn category_text(category: TerminalCategory) -> String {
    serde_json::to_value(category)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("{category:?}"))
}

fn visibility_text(status: VisibilityStatus) -> String {
    match status {
        VisibilityStatus::Idle => "idle".to_owned(),
        VisibilityStatus::Busy => "busy".to_owned(),
        VisibilityStatus::RequiresAction => "requires_action".to_owned(),
    }
}

fn linked_text(linked: bool) -> String {
    if linked {
        "linked".to_owned()
    } else {
        "missing".to_owned()
    }
}

/// 按同一语义类别比较两侧只读投影，产出双读报告。
///
/// 身份核对消费登记簿：session↔turn、prompt↔run 与 v2 run↔kernel run 的
/// 跨链都必须存在且指向被核对的 Turn／Run；结果按正文摘要比较；终态与忙闲
/// 按归一化类别比较；绑定按接纳时冻结的摘要比较。
pub fn compare(input: DualReadInput<'_>) -> Result<DualReadReport, HostAdapterError> {
    let turn_id = TurnId::new(input.kernel.turn_id.clone());
    let run_id = core_contracts::agent_kernel::RunId::new(input.kernel.run_id.clone());
    let mut checks = Vec::new();
    let mut mismatches = Vec::new();

    let mut record = |category: &str, matched: bool, legacy: String, kernel: String| {
        checks.push(DualReadCheck {
            category: category.to_owned(),
            matched,
        });
        if !matched {
            mismatches.push(DualReadMismatch {
                category: category.to_owned(),
                legacy,
                kernel,
            });
        }
    };

    // 身份：session↔turn、prompt↔run、v2 run↔kernel run 跨链。
    let session_turn = input.identity.has_link(
        "v2_session",
        input.session_id.as_str(),
        Some(&turn_id),
        None,
    )?;
    record(
        "identity.session_turn",
        session_turn,
        linked_text(session_turn),
        input.kernel.turn_id.clone(),
    );
    let prompt_run =
        input
            .identity
            .has_link("v2_prompt", input.prompt_key, Some(&turn_id), Some(&run_id))?;
    record(
        "identity.prompt_run",
        prompt_run,
        linked_text(prompt_run),
        input.kernel.run_id.clone(),
    );
    let cross_run = match &input.legacy.run_id {
        Some(legacy_run) => {
            input
                .identity
                .has_link("v2_run", legacy_run, Some(&turn_id), Some(&run_id))?
        }
        None => false,
    };
    record(
        "identity.cross_run",
        cross_run,
        linked_text(cross_run),
        input.kernel.run_id.clone(),
    );

    // 结果：正文摘要一致（两侧都无回复视为一致）。
    let reply_matched = input.legacy.reply_digest == input.kernel.reply_digest;
    record(
        "result.reply",
        reply_matched,
        input
            .legacy
            .reply_digest
            .clone()
            .unwrap_or_else(|| "<none>".to_owned()),
        input
            .kernel
            .reply_digest
            .clone()
            .unwrap_or_else(|| "<none>".to_owned()),
    );

    // 终态：归一化类别一致。
    let terminal_matched = input.legacy.terminal == input.kernel.terminal;
    record(
        "terminal",
        terminal_matched,
        category_text(input.legacy.terminal),
        category_text(input.kernel.terminal),
    );

    // 忙闲：观测时刻的公开类别一致。
    let visibility_matched = input.legacy.visibility == input.kernel.visibility;
    record(
        "visibility",
        visibility_matched,
        visibility_text(input.legacy.visibility),
        visibility_text(input.kernel.visibility),
    );

    // 绑定：与接纳时冻结的摘要一致。
    let binding_matched = input.kernel.binding_digest == input.expected_binding_digest.value;
    record(
        "binding",
        binding_matched,
        input.expected_binding_digest.value.clone(),
        input.kernel.binding_digest.clone(),
    );

    let consistent = mismatches.is_empty();
    Ok(DualReadReport {
        schema_version: 1,
        session_id: input.session_id.as_str().to_owned(),
        prompt_key: input.prompt_key.to_owned(),
        consistent,
        cutover_blocked: !consistent,
        checks,
        mismatches,
    })
}

#[cfg(test)]
#[path = "../../../tests/unit/service/agent_kernel/dual_read/tests.rs"]
mod tests;
