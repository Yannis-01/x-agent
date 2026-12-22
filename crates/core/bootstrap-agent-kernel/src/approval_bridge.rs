//! Public approval replies route to durable kernel truth, then resume the owner.
use agent_runtime_contracts::agent_kernel::{
    AgentKernelLoopFactoryService, LoadRun, ResumeRunRequest, RunState, RunStore,
};
use codeagent_plugin_authorization_and_approval::kernel_policy::{
    ApprovalLedger, ApprovalState, KernelPolicyAdapter, KernelPolicyAssembly, SqliteApprovalLedger,
};
use codeagent_plugin_permission_approval::{
    contracts::permission_approval::*,
    permission_approval::config::{KernelApprovalBridge, KernelApprovalPrincipal},
};
use core_contracts::{ApprovalId, agent_kernel::OperationId};
use futures_util::future::BoxFuture;
use std::{path::PathBuf, sync::Arc};

pub struct ApprovalBridge {
    pub data_dir: PathBuf,
    pub context: cordis_rs::Context,
    pub gateway: Arc<
        std::sync::Mutex<codeagent_plugin_authorization_and_approval::gateway::CapabilityGateway>,
    >,
}

impl KernelApprovalBridge for ApprovalBridge {
    fn pending(
        &self,
        principal: KernelApprovalPrincipal,
    ) -> BoxFuture<'_, Result<Vec<PendingPermission>, ApprovalError>> {
        Box::pin(async move {
            let ledger =
                SqliteApprovalLedger::open(self.data_dir.join("db/agent-kernel-approvals.sqlite"))
                    .map_err(|_| ApprovalError::Unavailable)?;
            let store = super::open_run_store(&self.data_dir.join("db/agent-kernel.sqlite"))
                .await
                .map_err(|_| ApprovalError::Unavailable)?;
            let mut pending = Vec::new();
            for record in ledger.pending().map_err(|_| ApprovalError::Unavailable)? {
                if !permitted(&principal, &record.request.subject) {
                    continue;
                }
                let run_id = record.request.run_id.clone();
                let snapshot = store
                    .load(LoadRun {
                        turn_id: record.request.turn_id.clone(),
                        run_id,
                    })
                    .await
                    .map_err(|_| ApprovalError::Unavailable)?;
                if matches!(snapshot.state, RunState::Terminated(_)) {
                    continue;
                }
                let is_danger = record
                    .tool_name
                    .as_deref()
                    .and_then(|tool| danger_mark(tool, &record.request.final_args));
                pending.push(PendingPermission {
                    id: record.approval_id.as_str().to_owned(),
                    session_id: record.session_id,
                    message_id: None,
                    call_id: Some(record.request.call_id.as_str().to_owned()),
                    title: Some(format!(
                        "确认执行工具 {}",
                        record.tool_name.as_deref().unwrap_or("tool")
                    )),
                    metadata: record
                        .request
                        .final_args
                        .as_object()
                        .map(|map| map.iter().map(|(k, v)| (k.clone(), v.clone())).collect()),
                    permission: record.tool_name.map(serde_json::Value::String),
                    patterns: Vec::new(),
                    status: PendingPermissionStatus::Pending,
                    agent_id: None,
                    agent_name: None,
                    agent_color: None,
                    is_danger,
                    virtual_tool: None,
                    // 内核审批账目不保存创建请求时补充的扩展数据，这里按空值返回。
                    extras: Default::default(),
                });
            }
            Ok(pending)
        })
    }
    fn reply(
        &self,
        principal: KernelApprovalPrincipal,
        request: ReplyPermission,
    ) -> BoxFuture<'_, Result<Option<bool>, ApprovalError>> {
        Box::pin(async move {
            let ledger = Arc::new(
                SqliteApprovalLedger::open(self.data_dir.join("db/agent-kernel-approvals.sqlite"))
                    .map_err(|_| ApprovalError::Unavailable)?,
            );
            let id = ApprovalId::new(request.request_id.clone());
            let Some(record) = ledger.load(&id).map_err(|_| ApprovalError::Unavailable)? else {
                return Ok(None);
            };
            // Possession of an approval ID is not authority. Check every fresh
            // caller before state inspection, replay or any durable mutation.
            if !permitted(&principal, &record.request.subject) {
                return Err(ApprovalError::NotFound);
            }
            // This host can issue one-call grants, but cannot install durable
            // rules. Reject Always before changing either ledger or mirror.
            if matches!(request.reply, Some(ReplyChoice::Always)) {
                return Err(ApprovalError::UnsupportedChoice);
            }
            let target = if matches!(request.reply, Some(ReplyChoice::Once)) {
                ApprovalState::Approved
            } else {
                ApprovalState::Denied
            };
            let store = super::open_run_store(&self.data_dir.join("db/agent-kernel.sqlite"))
                .await
                .map_err(|_| ApprovalError::Unavailable)?;
            let run_id = record.request.run_id.clone();
            let snapshot = store
                .load(LoadRun {
                    turn_id: record.request.turn_id.clone(),
                    run_id,
                })
                .await
                .map_err(|_| ApprovalError::Unavailable)?;
            if matches!(snapshot.state, RunState::Terminated(_)) {
                return if record.state == target {
                    Ok(Some(true))
                } else {
                    Err(ApprovalError::Gone(AskState::Cancelled))
                };
            }
            if record.state != ApprovalState::Pending && record.state != target {
                return Err(ApprovalError::AlreadyFinalized(
                    if record.state == ApprovalState::Approved {
                        AskState::Approved
                    } else {
                        AskState::Rejected
                    },
                ));
            }
            let adapter = KernelPolicyAdapter::new(KernelPolicyAssembly {
        approval_deadline: codeagent_plugin_authorization_and_approval::kernel_policy::ApprovalDeadlinePolicy::UntilCancelled,
                gateway: self.gateway.clone(),
                ledger,
                writer: store.clone(),
                tools: Default::default(),
                legacy_permission_tools: Default::default(),
                tool_verdict: None,
            });
            adapter
                .record_decision(
                    &id,
                    target,
                    &format!("public-reply:{}:{}", id.as_str(), target.as_str()),
                )
                .await
                .map_err(|_| ApprovalError::Unavailable)?;
            // Mirroring the decision may advance the Turn revision. Resume
            // against a fresh snapshot instead of the pre-decision revision.
            let run_id = record.request.run_id.clone();
            let snapshot = store
                .load(LoadRun {
                    turn_id: record.request.turn_id.clone(),
                    run_id,
                })
                .await
                .map_err(|_| ApprovalError::Unavailable)?;
            if !matches!(snapshot.state, RunState::Terminated(_)) {
                let factory = self
                    .context
                    .get::<AgentKernelLoopFactoryService>()
                    .map_err(|_| ApprovalError::Unavailable)?;
                factory
                    .call_async(|service, _| async move {
                        service
                            .api
                            .resume(ResumeRunRequest {
                                schema_version: 1,
                                operation_id: OperationId::new(format!(
                                    "approval-reply-{}-{}",
                                    id.as_str(),
                                    snapshot.revision
                                )),
                                run_id: snapshot.handle.run_id,
                                expected_revision: snapshot.revision,
                            })
                            .await
                    })
                    .await
                    .map_err(|_| ApprovalError::Unavailable)?
                    .map_err(|_| ApprovalError::Unavailable)?;
            }
            Ok(Some(true))
        })
    }
}

/// 内核审批没有权限插件给出的规则内容，按实际命令判定；判定规则与审批插件一致。
fn danger_mark(tool: &str, arguments: &serde_json::Value) -> Option<bool> {
    if !matches!(tool, "Bash" | "PowerShell") {
        return None;
    }
    let command = arguments
        .get("command")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    Some(
        codeagent_plugin_permission_approval::permission_approval::danger_marking::is_dangerous_shell_ask(
            tool, None, command,
        ),
    )
}

pub fn permitted(
    principal: &KernelApprovalPrincipal,
    subject: &core_contracts::agent_kernel::SubjectRef,
) -> bool {
    match principal {
        KernelApprovalPrincipal::LocalOperator => true,
        KernelApprovalPrincipal::User(user) => {
            subject.subject_kind == "user" && subject.subject_id.as_str() == user
        }
    }
}
