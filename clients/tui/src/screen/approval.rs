//! 待审批详情、显式决定和不确定结果重试。

use super::{Screen, safe_line};
use crate::{Result, command::request_id};
use agent_client_sdk::{Client, ClientError, PendingApproval};
use agent_contracts::{ApprovalDecision, ApprovalDecisionKind};
use std::{
    io::Write,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Default)]
pub(super) struct ApprovalPrompt {
    viewed: Option<PendingApproval>,
    command: Option<ApprovalDecision>,
}

impl<W: Write> Screen<W> {
    pub(crate) async fn show_approval(&mut self, client: &Client) -> Result<()> {
        let detail = client.pending_approval(self.session()).await?;
        if detail != self.approval.viewed {
            self.approval.command = None;
        }
        self.approval.viewed = detail;
        let Some(detail) = &self.approval.viewed else {
            return Ok(self.line("当前会话没有待审批事项。")?);
        };
        let permissions = if detail.permissions.is_empty() {
            "无".to_owned()
        } else {
            detail
                .permissions
                .iter()
                .map(|scope| safe_line(scope))
                .collect::<Vec<_>>()
                .join("、")
        };
        let remaining = detail.expires_at.saturating_sub(unix_now()?);
        let summary = format!(
            "审批 {} · Turn {} (版本 {})\n插件 {}@{} · {} / {} · 风险 {}\n权限 {} · 参数摘要 {} · 剩余 {} 秒",
            safe_line(&detail.approval_id),
            safe_line(&detail.turn_id),
            detail.turn_state_version,
            safe_line(&detail.plugin_id),
            safe_line(&detail.plugin_version),
            safe_line(&detail.capability),
            safe_line(&detail.action),
            safe_line(&detail.risk),
            permissions,
            detail.parameter_digest,
            remaining,
        );
        self.line(&summary)?;
        self.line("使用 /approval yes 批准、/approval deny 拒绝或 /approval cancel 取消。")?;
        Ok(())
    }

    pub(crate) async fn decide_approval(
        &mut self,
        client: &Client,
        decision: ApprovalDecisionKind,
    ) -> Result<()> {
        let detail = self
            .approval
            .viewed
            .as_ref()
            .ok_or("请先使用 /approval 查看待审批事项。")?;
        if let Some(command) = &self.approval.command {
            if command.decision != decision {
                return Err(
                    "上一决定结果未知。请重试同一决定，或用 /approval 查看当前状态。".into(),
                );
            }
        } else {
            // 首次提交重新核对完整绑定。若审批已换发，用户必须先查看新详情。
            let current = client.pending_approval(self.session()).await?;
            if current.as_ref() != Some(detail) || detail.expires_at <= unix_now()? {
                self.approval.viewed = None;
                return Err("审批已变化或过期，请重新使用 /approval 查看。".into());
            }
            let request = request_id()?;
            self.approval.command = Some(ApprovalDecision {
                approval_id: detail.approval_id.as_str().into(),
                request_id: request.as_str().into(),
                idempotency_key: request.as_str().into(),
                turn_state_version: detail.turn_state_version,
                decision,
            });
        }
        let command = self.approval.command.as_ref().expect("已固定原审批决定");
        match client.respond_pending_approval(detail, command).await {
            Ok(_) => {
                self.approval = ApprovalPrompt::default();
                self.line("审批决定已提交。")?;
                Ok(())
            }
            Err(error) => {
                match &error {
                    ClientError::Api(problem)
                        if problem.status == 503 && problem.reported_retryable() == Some(false) =>
                    {
                        self.approval = ApprovalPrompt::default();
                        self.line("审批结果待核对，请使用 /approval 刷新持久状态。")?;
                    }
                    ClientError::Api(problem)
                        if matches!(problem.status, 400 | 401 | 403 | 404)
                            || (problem.status == 409 && !problem.retryable) =>
                    {
                        self.approval = ApprovalPrompt::default();
                    }
                    _ => {
                        // 写锁争用或回执丢失保留原命令，防止生成新幂等键或更换决定。
                        self.line("如需重试，请再次输入相同的审批命令。")?;
                    }
                }
                Err(error.into())
            }
        }
    }
}

fn unix_now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

#[cfg(test)]
#[path = "../../tests/unit/screen/approval/tests.rs"]
mod tests;
