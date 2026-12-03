//! Pure request-state decisions; storage owns atomic command deduplication.
use permission_approval_contracts::permission_approval::*;

/// Business request transition rules.
pub struct ApprovalStateMachine;
impl ApprovalStateMachine {
    /// Decide one new command after replay lookup and deadline processing.
    pub fn decide(
        state: AskState,
        command: &AskCommand,
        always_offered: bool,
    ) -> Result<AskState, ApprovalError> {
        if state != AskState::Pending {
            return if matches!(command, AskCommand::Expire) {
                Ok(state)
            } else {
                Err(ApprovalError::AlreadyFinalized(state))
            };
        }
        match command {
            AskCommand::Reply(reply, _) => match reply.choice {
                ReplyChoice::Once => Ok(AskState::Approved),
                ReplyChoice::Always if always_offered => Ok(AskState::Approved),
                ReplyChoice::Always => Err(ApprovalError::InvalidChoice),
                ReplyChoice::Reject => Ok(AskState::Rejected),
            },
            AskCommand::Cancel(_) => Ok(AskState::Cancelled),
            AskCommand::Expire => Ok(AskState::Expired),
        }
    }
}
