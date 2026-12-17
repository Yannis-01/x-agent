//! Object-safe AgentKernel ToolPort adapter (ports.md 4.4,
//! adapters_and_migration.md 3.3/3.4, commit_and_recovery.md 3.2/3.6/3.7).
//!
//! The adapter splits the existing ToolGateway into a side-effect-free prepare
//! half and a permit-gated execute half:
//!
//! - `prepare_and_gate` freezes rewritten arguments and a pure Before verdict.
//!   It neither executes the tool nor asks the user. The kernel policy gate
//!   consumes that verdict and durably parks Ask calls before issuing a permit.
//!   Standalone legacy adapters still ask during execution.
//!
//! - `commit_and_execute` verifies the RunStore-issued ExecutionPermit against
//!   the frozen preparation, accepts the permit_id at most once through the
//!   durable receipt store, then reuses the runtime invoke (tool body + After
//!   governance) in a background worker. A replay returns the original receipt
//!   or PermitConsumed and never re-enters the body.
//! - `query_receipt` reads the durable receipt across restarts. Unknown never
//!   means not-executed; a crossed gate without trustworthy evidence stays
//!   Unknown for the recovery path to reconcile.

use std::sync::Arc;

use agent_runtime_contracts::agent_kernel::{
    ExecuteToolCall, PrepareToolCall, PreparedToolCall, ReceiptQueryResult, ToolCatalogQuery,
    ToolCatalogSnapshot, ToolDefinitionView, ToolExecutionMode, ToolExecutionReport, ToolPort,
    ToolReceipt, ToolReceiptQuery,
};
use core_contracts::agent_kernel::{
    CancellationData, DenialData, DenialReason, Digest, KernelError, KernelErrorCode, PermitId,
    RetryHint, ToolFailureData, ToolOutcome, ToolResultData, validate_kernel_id,
};
use core_contracts::{CancellationToken, ToolCallId};
use futures_util::future::BoxFuture;
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tool_execution_contracts::{
    ToolCall, ToolCallContext, ToolExecutionMode as RuntimeMode, ToolExecutionState, ToolGateway,
    ToolInvocationResult, ToolName, ToolOutcome as RuntimeOutcome, ToolPreparation,
    ToolRuntimeError, ToolRuntimeService,
};

use super::digest;
use super::hook_audit::ToolHookAudit;
use super::owner::{ExecutionOwnerRegistry, PreparedEntry, WorkerEntry};
use super::receipt_store::{
    Acceptance, ReceiptRow, ReceiptState, SettledReceipt, SqliteReceiptStore,
};

/// Trusted factory of the runtime call context for one preparation. The host
/// supplies the access policy, session and deadline; model input never selects
/// them.
pub type ToolContextFactory =
    Arc<dyn Fn(&PrepareToolCall) -> Result<ToolCallContext, KernelError> + Send + Sync>;

/// The fixed tool catalog frozen at assembly; each Run binds it by digest.
#[derive(Clone, Debug)]
pub struct FrozenCatalog {
    /// Tool entries of the fixed catalog.
    pub tools: Vec<ToolDefinitionView>,
    /// Digest of the whole catalog.
    pub digest: Digest,
}

impl FrozenCatalog {
    /// Freezes a catalog and computes its deterministic digest.
    pub fn new(tools: Vec<ToolDefinitionView>) -> Result<Self, KernelError> {
        let value = serde_json::to_value(&tools)
            .map_err(|_| kernel_error(KernelErrorCode::Internal, "catalog projection failed"))?;
        let digest = digest::catalog_digest(&value)?;
        Ok(Self { tools, digest })
    }
}

/// AgentKernel ToolPort adapter over the existing Tool Runtime.
pub struct KernelToolPort {
    runtime: Arc<ToolRuntimeService>,
    context: ToolContextFactory,
    hook_audit: ToolHookAudit,
    receipts: Arc<SqliteReceiptStore>,
    owners: Arc<ExecutionOwnerRegistry>,
    catalog: FrozenCatalog,
    executor: Handle,
    kernel_approvals: bool,
}

impl KernelToolPort {
    /// Builds the adapter from trusted assembly parts.
    pub fn new(
        runtime: Arc<ToolRuntimeService>,
        context: ToolContextFactory,
        hook_audit: ToolHookAudit,
        receipts: Arc<SqliteReceiptStore>,
        catalog: FrozenCatalog,
        executor: Handle,
    ) -> Self {
        Self {
            runtime,
            context,
            hook_audit,
            receipts,
            owners: Arc::new(ExecutionOwnerRegistry::new()),
            catalog,
            executor,
            kernel_approvals: false,
        }
    }

    /// Uses the kernel policy approval and grant as the authority for Ask.
    pub fn with_kernel_approvals(mut self) -> Self {
        self.kernel_approvals = true;
        self
    }

    /// The execution owner registry, for retirement drain.
    pub fn owners(&self) -> Arc<ExecutionOwnerRegistry> {
        self.owners.clone()
    }

    /// Closes the adapter to new work, cancels resident tokens and workers and
    /// joins the drained executions. Durable receipts survive for query.
    pub async fn retire(&self) {
        if let Ok(joins) = self.owners.close() {
            for join in joins {
                let _ = join.await;
            }
        }
    }

    fn catalog_entry(&self, tool_name: &str) -> Result<&ToolDefinitionView, KernelError> {
        self.catalog
            .tools
            .iter()
            .find(|entry| entry.tool_name == tool_name)
            .ok_or_else(|| {
                kernel_error(
                    KernelErrorCode::InvalidInput,
                    "tool is not a member of the fixed Run catalog",
                )
            })
    }
}

impl ToolPort for KernelToolPort {
    fn catalog<'a>(
        &'a self,
        query: ToolCatalogQuery,
    ) -> BoxFuture<'a, Result<ToolCatalogSnapshot, KernelError>> {
        Box::pin(async move {
            Ok(ToolCatalogSnapshot {
                run_id: query.run_id,
                catalog_digest: self.catalog.digest.clone(),
                tools: self.catalog.tools.clone(),
            })
        })
    }

    fn prepare_and_gate<'a>(
        &'a self,
        request: PrepareToolCall,
    ) -> BoxFuture<'a, Result<PreparedToolCall, KernelError>> {
        Box::pin(async move {
            if self.owners.is_closed() {
                return Err(not_ready());
            }
            validate_kernel_id(request.call_id.as_str())?;
            validate_kernel_id(request.run_id.as_str())?;
            validate_kernel_id(request.turn_id.as_str())?;
            request.tool_catalog_digest.validate()?;
            if request.tool_catalog_digest != self.catalog.digest {
                return Err(kernel_error(
                    KernelErrorCode::BindingChanged,
                    "prepared catalog digest does not match the fixed Run catalog",
                ));
            }
            let tool_name = ToolName::new(request.tool_name.clone()).map_err(|_| {
                kernel_error(KernelErrorCode::InvalidInput, "tool name is not canonical")
            })?;
            let entry = self.catalog_entry(&request.tool_name)?;
            // Fail closed: an unclassified tool, or one whose permission hooks are
            // neither pure nor explicitly registered on the legacy permission path,
            // never enters the kernel execution path.
            if !self.hook_audit.is_auto_executable(&tool_name) {
                return Err(KernelError {
                    retry_hint: Some(RetryHint::NotRetryable),
                    ..kernel_error(
                        KernelErrorCode::IncompatibleService,
                        "tool hooks are not audited for kernel execution",
                    )
                });
            }

            let call = ToolCall {
                call_id: ToolCallId::new(request.call_id.as_str()),
                name: tool_name,
                arguments: request.arguments.clone(),
            };
            let context = (self.context)(&request)?;
            // Side-effect-free front half: rewrite, schema, validation, mode.
            let preparation = self
                .runtime
                .prepare(call, context)
                .await
                .map_err(|error| map_runtime_error(error, &request))?;
            let prepared = match preparation {
                ToolPreparation::Ready(prepared) => prepared,
                ToolPreparation::Finished(result) => {
                    return Err(map_finished(result, &request));
                }
            };

            let data = prepared.data();
            let final_args = data.effective_arguments().clone();
            let mode = map_mode(data.mode());
            let info = data.registration();
            let args_digest = digest::args_digest(&final_args)?;
            let tool_binding_digest = digest::tool_binding_digest(
                &request.tool_name,
                &info.schema.description,
                &info.schema.input_schema,
            )?;
            let cancel = data.context().request().cancellation_token.clone();
            let result = PreparedToolCall {
                run_id: request.run_id.clone(),
                turn_id: request.turn_id.clone(),
                call_id: request.call_id.clone(),
                tool_name: request.tool_name.clone(),
                final_args,
                args_digest,
                tool_binding_digest,
                execution_mode: mode,
                idempotency: entry.idempotency,
                receipt_query: entry.receipt_query,
            };
            let verdict = crate::runtime::prepared_verdict(&prepared);
            self.owners.insert_prepared(
                request.run_id.clone(),
                request.call_id.clone(),
                PreparedEntry {
                    prepared,
                    cancel,
                    verdict,
                },
            )?;
            Ok(result)
        })
    }

    fn commit_and_execute<'a>(
        &'a self,
        request: ExecuteToolCall,
    ) -> BoxFuture<'a, Result<ToolExecutionReport, KernelError>> {
        Box::pin(async move {
            if self.owners.is_closed() {
                return Err(not_ready());
            }
            let prepared = request.prepared.clone();
            let permit = request.permit.clone();
            verify_permit(&prepared, &permit)?;

            // Durable one-time acceptance: a replay never re-enters the body.
            let acceptance = self.receipts.accept(
                permit.permit_id.as_str(),
                prepared.call_id.as_str(),
                prepared.run_id.as_str(),
                prepared.turn_id.as_str(),
                request.idempotency_key.as_deref(),
            )?;
            if let Acceptance::Existing(row) = acceptance {
                if row.state.is_settled() {
                    return Ok(ToolExecutionReport {
                        receipt: row_to_receipt(&row)?,
                    });
                }
                return Err(KernelError {
                    retry_hint: Some(RetryHint::QueryFirst),
                    run_id: Some(prepared.run_id.clone()),
                    call_id: Some(prepared.call_id.clone()),
                    ..kernel_error(
                        KernelErrorCode::PermitConsumed,
                        "permit already accepted; query the receipt instead of re-executing",
                    )
                });
            }

            let entry = match self
                .owners
                .take_prepared(&prepared.run_id, &prepared.call_id)?
            {
                Some(entry) => entry,
                None => {
                    // No resident preparation (e.g. after a restart): the gate
                    // was crossed but preparation cannot be proven. Stay Unknown.
                    self.receipts.settle(
                        permit.permit_id.as_str(),
                        &SettledReceipt {
                            state: ReceiptState::Unknown,
                            receipt_id: None,
                            outcome: None,
                            receipt_digest: None,
                        },
                    )?;
                    return Err(KernelError {
                        retry_hint: Some(RetryHint::QueryFirst),
                        ..kernel_error(
                            KernelErrorCode::ReceiptUnavailable,
                            "prepared call is not resident; recover via query_receipt",
                        )
                    });
                }
            };

            // The resident token may have been replaced while this Run was
            // parked. A permit for one frozen input cannot authorize another.
            let data = entry.prepared.data();
            if data.call().name.as_str() != prepared.tool_name
                || data.effective_arguments() != &prepared.final_args
                || digest::args_digest(data.effective_arguments())? != permit.args_digest
            {
                entry.cancel.cancel();
                self.receipts.settle(
                    permit.permit_id.as_str(),
                    &SettledReceipt {
                        state: ReceiptState::Unknown,
                        receipt_id: None,
                        outcome: None,
                        receipt_digest: None,
                    },
                )?;
                return Err(kernel_error(
                    KernelErrorCode::ArgumentsChanged,
                    "resident preparation does not match the permitted input",
                ));
            }

            if self.kernel_approvals {
                crate::runtime::approve_prepared(&entry.prepared).map_err(|_| {
                    kernel_error(
                        KernelErrorCode::PolicyUnavailable,
                        "runtime preparation cannot accept kernel approval",
                    )
                })?;
            }

            let (sender, receiver) = oneshot::channel();
            let cancel = entry.cancel.clone();
            let join = spawn_worker(
                self.runtime.clone(),
                self.receipts.clone(),
                prepared.clone(),
                permit.clone(),
                request.cancellation.clone(),
                entry,
                sender,
                &self.executor,
            );
            self.owners
                .insert_worker(permit.permit_id.clone(), WorkerEntry { join, cancel })?;

            let outcome = receiver
                .await
                .map_err(|_| kernel_error(KernelErrorCode::Internal, "execution worker stopped"))?;
            self.owners.remove_worker(&permit.permit_id)?;
            match outcome {
                WorkerResult::Settled(receipt) => Ok(ToolExecutionReport { receipt }),
                WorkerResult::Unknown => Err(KernelError {
                    retry_hint: Some(RetryHint::ReconcileFirst),
                    run_id: Some(prepared.run_id.clone()),
                    call_id: Some(prepared.call_id.clone()),
                    ..kernel_error(
                        KernelErrorCode::ReceiptUnavailable,
                        "crossed gate without a trustworthy receipt; query and reconcile",
                    )
                }),
            }
        })
    }

    fn query_receipt<'a>(
        &'a self,
        query: ToolReceiptQuery,
    ) -> BoxFuture<'a, Result<ReceiptQueryResult, KernelError>> {
        Box::pin(async move {
            // Call IDs can recur in different Runs. A missing permit cannot be
            // resolved by selecting an unrelated call's most recent receipt.
            let row = self.receipts.query_by_permit(query.permit_id.as_str())?;
            let Some(row) = row else {
                return Ok(ReceiptQueryResult::Unknown);
            };
            if row.call_id != query.call_id.as_str()
                || query
                    .idempotency_key
                    .as_ref()
                    .is_some_and(|key| row.idempotency_key.as_ref() != Some(key))
            {
                return Ok(ReceiptQueryResult::Unknown);
            }
            match row.state {
                ReceiptState::Pending => Ok(ReceiptQueryResult::Pending),
                ReceiptState::Unknown => Ok(ReceiptQueryResult::Unknown),
                ReceiptState::Confirmed => Ok(ReceiptQueryResult::Confirmed(row_to_receipt(&row)?)),
                ReceiptState::NotExecuted => {
                    Ok(ReceiptQueryResult::NotExecuted(row_to_receipt(&row)?))
                }
            }
        })
    }
}

/// Terminal result reported by the background worker to the waiting caller.
enum WorkerResult {
    Settled(ToolReceipt),
    Unknown,
}

#[allow(clippy::too_many_arguments)]
fn spawn_worker(
    runtime: Arc<ToolRuntimeService>,
    receipts: Arc<SqliteReceiptStore>,
    prepared: PreparedToolCall,
    permit: core_contracts::agent_kernel::ExecutionPermit,
    req_cancel: CancellationToken,
    entry: PreparedEntry,
    sender: oneshot::Sender<WorkerResult>,
    executor: &Handle,
) -> tokio::task::JoinHandle<()> {
    executor.spawn(async move {
        // 权限结论已在裁决阶段使用完毕；执行阶段只需要准备结果与取消信号。
        let PreparedEntry {
            prepared: token,
            cancel,
            verdict: _,
        } = entry;
        let invoke = runtime.invoke(token);
        tokio::pin!(invoke);
        let result = tokio::select! {
            biased;
            _ = req_cancel.cancelled() => { cancel.cancel(); invoke.await }
            settled = &mut invoke => settled,
        };
        let settled = match result {
            Ok(invocation) => settle_from_invocation(&invocation, &prepared, &permit),
            Err(_) => SettledReceipt {
                state: ReceiptState::Unknown,
                receipt_id: None,
                outcome: None,
                receipt_digest: None,
            },
        };
        // The receipt is durable even if the caller stopped waiting.
        let _ = receipts.settle(permit.permit_id.as_str(), &settled);
        let worker_result = if settled.state.is_settled() {
            match build_receipt(&prepared, &permit, &settled) {
                Some(receipt) => WorkerResult::Settled(receipt),
                None => WorkerResult::Unknown,
            }
        } else {
            WorkerResult::Unknown
        };
        let _ = sender.send(worker_result);
    })
}

fn settle_from_invocation(
    invocation: &ToolInvocationResult,
    prepared: &PreparedToolCall,
    permit: &core_contracts::agent_kernel::ExecutionPermit,
) -> SettledReceipt {
    let outcome = match invocation.outcome() {
        Ok(RuntimeOutcome::Completed(result)) => {
            if result.is_error {
                ToolOutcome::Failed(ToolFailureData {
                    error_kind: "tool_error".to_string(),
                    message: result.content.clone(),
                })
            } else {
                // Descriptors such as Read put the actual output in content and
                // only pagination metadata in structured. Prefer the model text.
                let content = if result.content.is_empty() {
                    result.structured.clone().unwrap_or_default()
                } else {
                    serde_json::Value::String(result.content.clone())
                };
                ToolOutcome::Succeeded(ToolResultData { content })
            }
        }
        Ok(RuntimeOutcome::Denied { reason, .. }) => ToolOutcome::Denied(DenialData {
            reason: DenialReason::Rejected,
            message: reason.clone(),
        }),
        Ok(RuntimeOutcome::Deferred { reason }) => ToolOutcome::Cancelled(CancellationData {
            reason: format!("deferred: {reason}"),
        }),
        Err(_) => match invocation.execution() {
            // Trustworthy evidence that the body never entered.
            ToolExecutionState::NotStarted => ToolOutcome::Cancelled(CancellationData {
                reason: "not-started".to_string(),
            }),
            // Crossed gate, body started, outcome unprovable: stay Unknown.
            _ => {
                return SettledReceipt {
                    state: ReceiptState::Unknown,
                    receipt_id: None,
                    outcome: None,
                    receipt_digest: None,
                };
            }
        },
    };
    let state = if matches!(outcome, ToolOutcome::Cancelled(_)) {
        ReceiptState::NotExecuted
    } else {
        ReceiptState::Confirmed
    };
    let receipt_id = format!("receipt-{}", permit.permit_id.as_str());
    let outcome_value = serde_json::to_value(&outcome).ok();
    let receipt_digest = outcome_value.as_ref().and_then(|value| {
        digest::receipt_digest(
            prepared.call_id.as_str(),
            permit.permit_id.as_str(),
            &receipt_id,
            value,
        )
        .ok()
    });
    SettledReceipt {
        state,
        receipt_id: Some(receipt_id),
        outcome: Some(outcome),
        receipt_digest,
    }
}

fn build_receipt(
    prepared: &PreparedToolCall,
    permit: &core_contracts::agent_kernel::ExecutionPermit,
    settled: &SettledReceipt,
) -> Option<ToolReceipt> {
    let receipt_id = settled.receipt_id.clone()?;
    let outcome = settled.outcome.clone()?;
    let receipt_digest = settled.receipt_digest.clone()?;
    Some(ToolReceipt {
        call_id: prepared.call_id.clone(),
        permit_id: permit.permit_id.clone(),
        receipt_id,
        outcome,
        receipt_digest,
    })
}

fn row_to_receipt(row: &ReceiptRow) -> Result<ToolReceipt, KernelError> {
    let receipt_id = row.receipt_id.clone().ok_or_else(|| {
        kernel_error(
            KernelErrorCode::Internal,
            "settled receipt row lacks identity",
        )
    })?;
    let outcome = row.outcome.clone().ok_or_else(|| {
        kernel_error(
            KernelErrorCode::Internal,
            "settled receipt row lacks outcome",
        )
    })?;
    let receipt_digest = row.receipt_digest.clone().ok_or_else(|| {
        kernel_error(
            KernelErrorCode::Internal,
            "settled receipt row lacks digest",
        )
    })?;
    Ok(ToolReceipt {
        call_id: core_contracts::agent_kernel::CallId::new(row.call_id.clone()),
        permit_id: PermitId::new(row.permit_id.clone()),
        receipt_id,
        outcome,
        receipt_digest,
    })
}

fn verify_permit(
    prepared: &PreparedToolCall,
    permit: &core_contracts::agent_kernel::ExecutionPermit,
) -> Result<(), KernelError> {
    if permit.schema_version == 0 {
        return Err(kernel_error(
            KernelErrorCode::PermitInvalid,
            "permit schema version is zero",
        ));
    }
    validate_kernel_id(permit.permit_id.as_str())?;
    permit.args_digest.validate()?;
    permit.tool_binding_digest.validate()?;
    if permit.call_id != prepared.call_id
        || permit.run_id != prepared.run_id
        || permit.turn_id != prepared.turn_id
    {
        return Err(kernel_error(
            KernelErrorCode::PermitInvalid,
            "permit identity does not match the frozen preparation",
        ));
    }
    if permit.args_digest != prepared.args_digest {
        return Err(kernel_error(
            KernelErrorCode::ArgumentsChanged,
            "permit arguments digest does not match the frozen preparation",
        ));
    }
    if permit.tool_binding_digest != prepared.tool_binding_digest {
        return Err(kernel_error(
            KernelErrorCode::BindingChanged,
            "permit tool binding digest does not match the frozen preparation",
        ));
    }
    Ok(())
}

fn map_mode(mode: RuntimeMode) -> ToolExecutionMode {
    match mode {
        RuntimeMode::Parallel => ToolExecutionMode::Concurrent,
        RuntimeMode::Exclusive => ToolExecutionMode::Exclusive,
    }
}

fn map_runtime_error(error: ToolRuntimeError, request: &PrepareToolCall) -> KernelError {
    let code = match &error {
        ToolRuntimeError::InvalidInput { .. }
        | ToolRuntimeError::InvalidDefinition { .. }
        | ToolRuntimeError::InvalidPreparation => KernelErrorCode::InvalidInput,
        ToolRuntimeError::NotFound { .. } | ToolRuntimeError::NotVisible { .. } => {
            KernelErrorCode::InvalidInput
        }
        ToolRuntimeError::Cancelled => KernelErrorCode::Cancelled,
        ToolRuntimeError::Timeout => KernelErrorCode::DeadlineExceeded,
        ToolRuntimeError::Access(_) => KernelErrorCode::IncompatibleService,
        ToolRuntimeError::StaleRegistration { .. } => KernelErrorCode::BindingChanged,
        _ => KernelErrorCode::Unavailable,
    };
    KernelError {
        run_id: Some(request.run_id.clone()),
        call_id: Some(request.call_id.clone()),
        ..kernel_error(code, "tool preparation failed")
    }
}

fn map_finished(result: Arc<ToolInvocationResult>, request: &PrepareToolCall) -> KernelError {
    match result.outcome() {
        Err(error) => map_runtime_error(error.clone(), request),
        Ok(_) => KernelError {
            run_id: Some(request.run_id.clone()),
            call_id: Some(request.call_id.clone()),
            ..kernel_error(
                KernelErrorCode::InvalidInput,
                "preparation settled without a bound call",
            )
        },
    }
}

fn kernel_error(code: KernelErrorCode, message: &str) -> KernelError {
    KernelError::new(code, message)
}

fn not_ready() -> KernelError {
    KernelError::new(
        KernelErrorCode::NotReady,
        "tool port generation is closed to new executions",
    )
}
