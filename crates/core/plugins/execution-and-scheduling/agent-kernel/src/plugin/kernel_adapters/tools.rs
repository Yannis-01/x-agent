//! Authorization is owned by the host tool adapter, outside the execution loop.
use agent_core_spec::agent_kernel as spec;
use agent_runtime_contracts::agent_kernel::{PolicyService, ToolPort};
use futures_util::future::BoxFuture;
use std::sync::Arc;

pub(crate) struct GatedTools {
    tools: Arc<dyn ToolPort>,
    policy: Arc<dyn PolicyService>,
}

impl GatedTools {
    pub(crate) fn new(tools: Arc<dyn ToolPort>, policy: Arc<dyn PolicyService>) -> Self {
        Self { tools, policy }
    }
}

impl spec::ToolPort for GatedTools {
    fn prepare<'a>(
        &'a self,
        request: spec::PrepareToolCall,
    ) -> BoxFuture<'a, Result<spec::PreparedToolCall, spec::KernelError>> {
        self.tools.prepare_and_gate(request)
    }
    fn catalog<'a>(
        &'a self,
        query: spec::ToolCatalogQuery,
    ) -> BoxFuture<'a, Result<spec::ToolCatalogSnapshot, spec::KernelError>> {
        self.tools.catalog(query)
    }

    fn prepare_and_gate<'a>(
        &'a self,
        input: spec::GateToolCall,
    ) -> BoxFuture<'a, Result<spec::ToolPreparation, spec::KernelError>> {
        Box::pin(async move {
            // CallPrepared already committed. During recovery the driver records
            // the human answer before reconstructing the live execution token.
            // Never run preparation hooks inside authorization as well.
            let prepared = input.restored.ok_or_else(|| {
                spec::KernelError::new(
                    spec::KernelErrorCode::InvalidInput,
                    "authorization requires a committed preparation",
                )
            })?;
            if prepared.run_id != input.request.run_id
                || prepared.turn_id != input.request.turn_id
                || prepared.call_id != input.request.call_id
                || prepared.tool_name != input.request.tool_name
            {
                return Err(spec::KernelError::new(
                    spec::KernelErrorCode::BindingChanged,
                    "authorization request differs from the committed preparation",
                ));
            }
            let (decision, resolution) = if let Some(approval) = &input.approval {
                let resolution = match input.approval_resolution {
                    Some(ref value) if !matches!(value, spec::ApprovalResolution::Pending) => {
                        value.clone()
                    }
                    _ => {
                        self.policy
                            .resolve(spec::ResolveApproval {
                                approval_id: approval.approval_id.clone(),
                                run_id: prepared.run_id.clone(),
                                turn_id: prepared.turn_id.clone(),
                                operation_id: spec::OperationId::new(format!(
                                    "approval-resolve:{}:{}",
                                    prepared.run_id, approval.approval_id
                                )),
                            })
                            .await?
                    }
                };
                let decision = match &resolution {
                    spec::ApprovalResolution::Pending => {
                        spec::ToolGateDecision::WaitingExternal(approval.clone())
                    }
                    spec::ApprovalResolution::Approved(grant) => {
                        spec::ToolGateDecision::Ready((**grant).clone())
                    }
                    spec::ApprovalResolution::Denied => {
                        denied(spec::DenialReason::Rejected, "approval denied")
                    }
                    spec::ApprovalResolution::Expired => {
                        denied(spec::DenialReason::ApprovalExpired, "approval expired")
                    }
                    spec::ApprovalResolution::Revoked => {
                        denied(spec::DenialReason::GrantRevoked, "approval revoked")
                    }
                    spec::ApprovalResolution::Cancelled => {
                        spec::ToolGateDecision::Aborted(spec::CancellationData {
                            reason: "approval-cancelled".into(),
                        })
                    }
                };
                (decision, Some(resolution))
            } else {
                let decision = self
                    .policy
                    .decide(spec::PolicyDecisionRequest {
                        turn_id: prepared.turn_id.clone(),
                        run_id: prepared.run_id.clone(),
                        call_id: prepared.call_id.clone(),
                        subject: input.binding.subject,
                        subject_digest: input.binding.subject_digest,
                        final_args: prepared.final_args.clone(),
                        args_digest: prepared.args_digest.clone(),
                        tool_binding_digest: prepared.tool_binding_digest.clone(),
                        policy_generation: input.binding.policy_generation,
                        permission_boundary_digest: input.binding.permission_boundary_digest,
                    })
                    .await?;
                (
                    match decision {
                        spec::PolicyDecision::Allow(grant) => spec::ToolGateDecision::Ready(grant),
                        spec::PolicyDecision::Deny(fact) => {
                            spec::ToolGateDecision::Denied(spec::DenialData {
                                reason: fact.reason,
                                message: fact.message,
                            })
                        }
                        spec::PolicyDecision::NeedApproval(approval) => {
                            spec::ToolGateDecision::WaitingExternal(approval)
                        }
                    },
                    None,
                )
            };
            Ok(spec::ToolPreparation {
                prepared,
                decision,
                approval_resolution: resolution,
            })
        })
    }

    fn commit_and_execute<'a>(
        &'a self,
        request: spec::ExecuteToolCall,
    ) -> BoxFuture<'a, Result<spec::ToolExecutionReport, spec::KernelError>> {
        self.tools.commit_and_execute(request)
    }
    fn query_receipt<'a>(
        &'a self,
        query: spec::ToolReceiptQuery,
    ) -> BoxFuture<'a, Result<spec::ReceiptQueryResult, spec::KernelError>> {
        self.tools.query_receipt(query)
    }
}

fn denied(reason: spec::DenialReason, message: &str) -> spec::ToolGateDecision {
    spec::ToolGateDecision::Denied(spec::DenialData {
        reason,
        message: message.into(),
    })
}
