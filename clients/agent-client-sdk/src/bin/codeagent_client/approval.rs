//! 只有显式审批命令才读取本机的专用审批凭据。

use agent_client_sdk::ApprovalOperator;
use agent_contracts::{
    ApprovalDecision, ApprovalDecisionKind, ApprovalId, IdempotencyKey, RequestId,
};
use std::net::SocketAddr;

pub(super) async fn run(address: SocketAddr, args: &[&str]) -> super::CliResult<()> {
    match args {
        ["candidates"] | ["candidates", _] => {
            let after = args.get(1).copied();
            let page = ApprovalOperator::from_system_credentials(address)?
                .renewal_candidates(after)
                .await?;
            super::print_json(&page)
        }
        ["respond", approval, request, key, version, decision] => {
            let decision = match *decision {
                "approved" => ApprovalDecisionKind::Approved,
                "denied" => ApprovalDecisionKind::Denied,
                "cancelled" => ApprovalDecisionKind::Cancelled,
                _ => return Err("expected approved, denied or cancelled".into()),
            };
            let command = ApprovalDecision {
                approval_id: ApprovalId::from(*approval),
                request_id: RequestId::from(*request),
                idempotency_key: IdempotencyKey::from(*key),
                turn_state_version: version.parse()?,
                decision,
            };
            super::print_json(
                &ApprovalOperator::from_system_credentials(address)?
                    .respond(&command)
                    .await?,
            )
        }
        ["renew", approval, request, key, version] => {
            let version = version.parse()?;
            let result = ApprovalOperator::from_system_credentials(address)?
                .renew(
                    &ApprovalId::from(*approval),
                    &RequestId::from(*request),
                    &IdempotencyKey::from(*key),
                    version,
                )
                .await?;
            super::print_json(&result)
        }
        _ => Err("invalid approval command; see --help".into()),
    }
}
