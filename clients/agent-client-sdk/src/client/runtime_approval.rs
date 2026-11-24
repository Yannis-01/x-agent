//! 核对审批续期的 Turn 绑定。可信操作与普通客户端使用不同凭据入口。

use crate::{ApprovalOperator, ApprovalRenewalReceipt, ClientError};
use agent_contracts::{ApprovalId, IdempotencyKey, RequestId, TurnId, ValidationError};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApprovalRenewal {
    pub previous_approval_id: ApprovalId,
    /// 从原暂停 Turn 的快照读取，用于核对服务端回执。
    pub turn_id: TurnId,
    pub request_id: RequestId,
    pub idempotency_key: IdempotencyKey,
    pub turn_state_version: i64,
}

impl ApprovalOperator {
    /// 在原 Turn 时限内重新申请，使用相同命令重试时核对相同的后继版本。
    pub async fn renew_approval(
        &self,
        command: &ApprovalRenewal,
    ) -> Result<ApprovalRenewalReceipt, ClientError> {
        if command.turn_id.is_empty() {
            return Err(ClientError::InvalidCommand(ValidationError::MissingTurnId));
        }
        let Some(waiting_version) = command
            .turn_state_version
            .checked_add(1)
            .filter(|_| command.turn_state_version >= 0)
        else {
            return Err(ClientError::InvalidCommand(
                ValidationError::InvalidStateVersion,
            ));
        };
        let valid_key = |key: &str| {
            (1..=128).contains(&key.len()) && key.bytes().all(|value| value.is_ascii_graphic())
        };
        if !valid_key(command.request_id.as_str()) || !valid_key(command.idempotency_key.as_str()) {
            return Err(ClientError::Protocol(
                "invalid approval request or idempotency key",
            ));
        }
        let receipt = self
            .renew(
                &command.previous_approval_id,
                &command.request_id,
                &command.idempotency_key,
                command.turn_state_version,
            )
            .await?;
        if receipt.turn_id != command.turn_id.as_str()
            || receipt.turn_state_version != waiting_version
        {
            return Err(ClientError::Protocol(
                "renewed approval does not match the Turn",
            ));
        }
        Ok(receipt)
    }
}
