//! 同会话中的重复输入可查询已经接受但回执未收到的原提交。

use super::{Screen, safe_line};
use crate::{Result, command::request_id};
use agent_client_sdk::{Client, ClientError};
use agent_contracts::SubmitTurn;
use std::io::Write;

const MAX_PENDING_SUBMISSIONS: usize = 64;

impl<W: Write> Screen<W> {
    pub(crate) async fn submit_input(&mut self, client: &Client, input: &str) -> Result<()> {
        let previous = self
            .pending_submissions
            .iter()
            .position(|command| command.input == input)
            .and_then(|index| self.pending_submissions.remove(index));
        let replaying = previous.is_some();
        let command = match previous {
            Some(command) => command,
            None => {
                let id = request_id()?;
                SubmitTurn::new(
                    id.as_str().into(),
                    id.as_str().into(),
                    self.session().clone(),
                    input.into(),
                )
            }
        };
        match client.submit_turn(&command).await {
            Ok(receipt) => self.line(&format!(
                "已提交 {} ({})",
                safe_line(&receipt.turn_id),
                safe_line(&receipt.state)
            ))?,
            Err(error) => {
                if confirms_key_conflict(&error, command.request_id.as_str()) {
                    self.line("服务确认原幂等键已被其他请求使用。再次输入将发起新的提交。")?;
                } else if replaying || may_retry_submission(&error) {
                    // 本次请求被拒绝时，仍可能存在前一次未收到的回执。
                    self.pending_submissions.push_front(command);
                    self.pending_submissions.truncate(MAX_PENDING_SUBMISSIONS);
                    self.line("如需重试，请再次输入相同内容以核对原提交。")?;
                }
                return Err(error.into());
            }
        }
        Ok(())
    }
}

fn confirms_key_conflict(error: &ClientError, request_id: &str) -> bool {
    // SubmitTurn 只有幂等键与已有请求冲突时才返回这组字段。服务回显的请求标识用于关联原提交。
    matches!(error, ClientError::Api(problem)
        if problem.status == 409
            && problem.code == "conflict"
            && problem.reported_retryable() == Some(false)
            && problem.request_id.as_deref() == Some(request_id))
}

fn may_retry_submission(error: &ClientError) -> bool {
    match error {
        ClientError::InvalidCommand(_) => false,
        ClientError::Api(problem) => {
            problem.retryable
                || (problem.status >= 500 && problem.reported_retryable() != Some(false))
        }
        ClientError::HttpStatus(status) => *status == 429 || *status >= 500,
        _ => true,
    }
}
