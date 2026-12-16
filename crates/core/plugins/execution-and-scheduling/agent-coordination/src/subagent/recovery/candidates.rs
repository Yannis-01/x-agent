//! 恢复候选与批量恢复：筛选“可以再跑一次”的记录，并按调用方给的标识批量续命。
//!
//! 候选口径只认**上游分类**与重启投影：`Failed` 且 `error_type` 在映射表内，或上一进程遗留的
//! `Terminated` + `process_crashed`。续命自己写入的稳定分类（`cancelled`/`closing`/`start_failed`/
//! `faulted`/`run_failed`）一律不构成候选——续命已经试过一次，再自动重试同一条路径没有意义。
//!
//! 本进程内存里仍有记录的标识是**活的**：磁盘上的 `Pending`/`Running` 只有内存里也没有时才是
//! “上一进程遗留”。批量恢复与候选同源，因此两者放在同一个模块里：筛选口径一旦分叉，“进了
//! `attempts` 却没进候选”或反过来的矛盾就会出现。

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::subagent::{
    RecoveryAttempt, RecoveryCandidate, RecoveryCandidateErrorType, RecoveryCandidateStatus,
    RecoveryPipelineResult, SubagentStatus,
};
use core_contracts::{AgentId, SessionId};

use crate::subagent::result::ledger::{PROCESS_CRASHED, project_restart};
use crate::subagent::result::{RESULT_MAX_CHARS, truncate_tail};

use super::RecoveryLayer;
use super::SubagentRecovery;

/// 批量恢复时代入的续接提示。
///
/// 批量恢复的入参只有标识（契约固定），没有调用方写的消息，因此用一个固定的续接提示：
/// 它要说清“从断点继续”，但不假装知道断点在哪——上下文由子会话转录与运行时装配。
pub(super) const RESUME_PROMPT: &str = "Continue the interrupted task from where it stopped.";

/// 没有摘要时的固定文案（设计里写“无输出”）。
const NO_OUTPUT_SUMMARY: &str = "no output";

impl RecoveryLayer {
    /// 列出一个父会话下可以恢复的候选，按台账顺序（子代理标识）返回。
    pub(super) async fn candidate_list(
        &self,
        parent_session: &SessionId,
    ) -> Result<Vec<RecoveryCandidate>, AgentCoordinationError> {
        // 本进程内存里仍有记录的标识是**活的**：磁盘上的 `Pending`/`Running` 只有内存里
        // 也没有时才是“上一进程遗留”，见模块文档“活跃记录不是候选”。
        let live = self.gate.session_state(parent_session).records();
        // 有持久化台账时以磁盘为准（重启后内存为空）；没有时退回内存，保持测试与未接线装配。
        let mut records = match &self.ledger {
            Some(ledger) => ledger
                .list(parent_session)
                .await?
                .into_iter()
                .map(|record| match live.get(&record.plan.agent_id) {
                    // 同一条记录在内存里也有：内存是这次进程的当前事实（刚续命时它已被
                    // 重新打开为 `Running`，盘上那条还停在上一次运行），不能做重启投影。
                    Some(current) => current.clone(),
                    None => project_restart(&record, false),
                })
                .collect::<Vec<_>>(),
            None => live.values().cloned().collect(),
        };
        records.sort_by(|left, right| left.plan.agent_id.cmp(&right.plan.agent_id));
        let mut candidates = Vec::new();
        for record in &records {
            let error_type = match (record.status, record.error_type.as_deref()) {
                // 上游失败：分类已知才列出来。分类来源见设计的 C8 前置项。
                (SubagentStatus::Failed, Some(raw)) => candidate_error_type(Some(raw)),
                // 进程中断：重启后把上一进程遗留的 Pending/Running 投影成 Terminated +
                // process_crashed，它们可以续命，也应该出现在候选列表里。
                (SubagentStatus::Terminated, Some(PROCESS_CRASHED)) => {
                    Some(RecoveryCandidateErrorType::ProcessCrashed)
                }
                // `Terminated` 但分类不是进程中断（用户终止、续命失败等）可续命但不是候选。
                _ => None,
            };
            let Some(error_type) = error_type else {
                continue;
            };
            candidates.push(RecoveryCandidate {
                agent_id: record.plan.agent_id.clone(),
                error_type,
                // 恢复永远由调用方通过 `batch_recover` 选择；不再做“后续是否成功”的
                // 推荐等级比较（Completed 记录会被优先淘汰，这种比较在重启后不可靠）。
                status: RecoveryCandidateStatus::RecommendedRetry,
                summary: truncate_tail(
                    record
                        .summary
                        .as_deref()
                        .filter(|text| !text.trim().is_empty())
                        .unwrap_or(NO_OUTPUT_SUMMARY),
                    RESULT_MAX_CHARS,
                ),
            });
        }
        Ok(candidates)
    }

    /// 批量恢复一批子代理：不在候选里的进 `rejected_agent_ids`，其余逐个续跑。
    pub(super) async fn recover_batch(
        &self,
        parent_session: &SessionId,
        agent_ids: &[AgentId],
    ) -> Result<RecoveryPipelineResult, AgentCoordinationError> {
        let candidates = self.candidate_list(parent_session).await?;
        let mut attempts = Vec::with_capacity(agent_ids.len());
        let mut rejected_agent_ids = Vec::new();

        for agent_id in agent_ids {
            if !candidates
                .iter()
                .any(|candidate| candidate.agent_id == *agent_id)
            {
                // 未受理的标识原样回传：调用方据此区分“没救”和“救了但失败”。
                rejected_agent_ids.push(agent_id.clone());
                continue;
            }
            match self
                .resume_stopped(parent_session, agent_id, RESUME_PROMPT)
                .await
            {
                Ok(_) => attempts.push(RecoveryAttempt {
                    agent_id: agent_id.clone(),
                    success: true,
                    error: None,
                }),
                // 单个失败只记在它自己那项上：错误码是稳定标识，不带上游自由文本。
                Err(error) => attempts.push(RecoveryAttempt {
                    agent_id: agent_id.clone(),
                    success: false,
                    error: Some(error.code().to_owned()),
                }),
            }
        }

        Ok(RecoveryPipelineResult {
            attempts,
            rejected_agent_ids,
        })
    }
}

/// 台账里的 `error_type` → 恢复候选的失败类型；不在映射表里的值不构成候选。
///
/// 续命自己写入的稳定分类（`cancelled`/`closing`/`start_failed`/`faulted`/`run_failed`，见
/// [`crate::subagent::result::outcome`]）一律落到 `_` 分支：续命已经试过一次，再自动重试同一条
/// 路径没有意义。
fn candidate_error_type(error_type: Option<&str>) -> Option<RecoveryCandidateErrorType> {
    match error_type? {
        "rate_limit" => Some(RecoveryCandidateErrorType::RateLimit),
        "api_error" => Some(RecoveryCandidateErrorType::ApiError),
        "no_response_requested" => Some(RecoveryCandidateErrorType::NoResponseRequested),
        "process_crashed" => Some(RecoveryCandidateErrorType::ProcessCrashed),
        _ => None,
    }
}
