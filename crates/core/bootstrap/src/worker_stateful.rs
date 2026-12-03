//! 原生状态工具只能提议本插件有界快照，宿主负责鉴权、校验与事务提交。

use crate::worker_route::{VerifiedWorkerRoute, cancelled, category};
use codeagent_plugin_extension_management::{PluginPackagePin, VerifiedStateSchema};
use codeagent_plugin_session_management::storage::{
    PluginStateCall, PluginStateCallPlan, PluginStatePin, SqliteStore, StorageError,
};
use core_contracts::{CallContext, ErrorCategory};
use core_runtime_services::worker_host::remote::StatefulTextSnapshot;
use external_wire::worker::InvokeRequest;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio::{
    sync::{OwnedRwLockWriteGuard, RwLock},
    task::spawn_blocking,
    time::{Instant, timeout_at},
};

type SelectedGeneration = Option<(PluginPackagePin, u64)>;

#[derive(Clone)]
pub(crate) struct PluginStateGate(Arc<RwLock<SelectedGeneration>>);

impl PluginStateGate {
    pub(crate) fn new(initial: SelectedGeneration) -> Self {
        Self(Arc::new(RwLock::new(initial)))
    }

    /// 生命周期切换等待实际提交事务结束，再关闭旧代的任何写入入口。
    pub(crate) async fn freeze(&self) -> OwnedRwLockWriteGuard<SelectedGeneration> {
        Arc::clone(&self.0).write_owned().await
    }
}

#[derive(Clone)]
pub(crate) struct StatefulToolContext {
    pub(crate) store: SqliteStore,
    pub(crate) gate: PluginStateGate,
    pub(crate) plugin_id: String,
    pub(crate) pin: PluginPackagePin,
    pub(crate) schema: Arc<VerifiedStateSchema>,
    pub(crate) activation_revision: u64,
}

impl StatefulToolContext {
    pub(crate) async fn invoke(
        &self,
        route: &VerifiedWorkerRoute,
        request: InvokeRequest,
        context: CallContext,
        turn_version: i64,
    ) -> Result<String, ErrorCategory> {
        if context.idempotency_key.is_none() {
            return Err(ErrorCategory::PermissionDenied);
        }
        let deadline = Instant::from_std(context.deadline);
        let guard = tokio::select! {
            biased;
            () = cancelled(&context) => return Err(ErrorCategory::Cancelled),
            guard = timeout_at(deadline, Arc::clone(&self.gate.0).read_owned()) => guard.map_err(|_| ErrorCategory::Timeout)?,
        };
        if !guard.as_ref().is_some_and(|(pin, revision)| {
            pin == &self.pin && *revision == self.activation_revision
        }) {
            return Err(ErrorCategory::Conflict);
        }
        let scope = Scope::from_request(&request, turn_version);
        let lookup = self.clone();
        let lookup_scope = scope.clone();
        let plan = spawn_blocking(move || {
            lookup
                .store
                .plan_plugin_state_call(lookup.call(&lookup_scope))
        })
        .await
        .map_err(|_| ErrorCategory::Unavailable)?
        .map_err(storage_error)?;
        available(&context, deadline)?;
        let before = match plan {
            PluginStateCallPlan::Replay(output) => return Ok(output),
            PluginStateCallPlan::Run(before) => before,
        };
        self.schema
            .validate(&before.state.json)
            .map_err(|_| ErrorCategory::Unavailable)?;
        let snapshot = StatefulTextSnapshot {
            activation_revision: self.activation_revision,
            state_revision: before
                .revision
                .try_into()
                .map_err(|_| ErrorCategory::Unavailable)?,
            state_digest: &before.state.state_sha256,
            json: &before.state.json,
        };
        // 等待旧代状态门和账本读取期间，签名包的授权可能已被撤销。
        route.validate(&context)?;
        let reply = route
            .remote
            .invoke_stateful_text(request, snapshot, deadline, cancelled(&context))
            .await
            .map_err(category)?;
        if let Some(proposal) = &reply.proposal {
            self.schema
                .validate(proposal)
                .map_err(|_| ErrorCategory::Unavailable)?;
        }
        available(&context, deadline)?;
        let commit = self.clone();
        let route = route.clone();
        let result = spawn_blocking(move || {
            // 持锁到 SQLite 完成。调用 future 被撤回时，切换也不能越过正在提交的事务。
            let _guard = guard;
            let authorized = || available(&context, deadline).is_ok();
            let mut publication_failure = None;
            commit
                .store
                .commit_plugin_state_call_with_permit(
                    commit.call(&scope),
                    &before,
                    &reply.text,
                    reply.proposal.as_deref(),
                    authorized,
                    || {
                        route.try_state_publication_permit().map_err(|category| {
                            publication_failure = Some(category);
                            StorageError::Conflict(
                                "worker state publication was not authorized".into(),
                            )
                        })
                    },
                )
                .map_err(|error| {
                    publication_failure
                        .or_else(|| available(&context, deadline).err())
                        .unwrap_or_else(|| storage_error(error))
                })
        })
        .await
        .map_err(|_| ErrorCategory::Unavailable)??;
        Ok(result)
    }

    fn call<'a>(&'a self, scope: &'a Scope) -> PluginStateCall<'a> {
        PluginStateCall {
            pin: PluginStatePin {
                plugin_id: &self.plugin_id,
                plugin_version: &self.pin.version,
                package_sha256: &self.pin.package_sha256,
                schema_sha256: self.schema.digest(),
            },
            activation_revision: self.activation_revision,
            turn_id: &scope.turn_id,
            session_id: &scope.session_id,
            turn_version: scope.turn_version,
            key: &scope.key,
            input_sha256: &scope.input_sha256,
        }
    }
}

#[derive(Clone)]
struct Scope {
    turn_id: String,
    session_id: String,
    turn_version: i64,
    key: String,
    input_sha256: String,
}

impl Scope {
    fn from_request(request: &InvokeRequest, turn_version: i64) -> Self {
        let mut hash = Sha256::new();
        hash.update(b"codeagent.worker-stateful-text.input.v1\0");
        for part in [
            request.capability.as_bytes(),
            request.input.as_slice(),
            request.subject_id.as_deref().unwrap_or_default().as_bytes(),
            request
                .workspace_id
                .as_deref()
                .unwrap_or_default()
                .as_bytes(),
        ] {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part);
        }
        Self {
            turn_id: request.turn_id.clone(),
            session_id: request.session_id.clone(),
            turn_version,
            key: request.idempotency_key.clone(),
            input_sha256: format!("{:x}", hash.finalize()),
        }
    }
}

fn available(context: &CallContext, deadline: Instant) -> Result<(), ErrorCategory> {
    if context.is_cancelled() {
        return Err(ErrorCategory::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(ErrorCategory::Timeout);
    }
    Ok(())
}

fn storage_error(error: StorageError) -> ErrorCategory {
    match error {
        StorageError::Conflict(_)
        | StorageError::DuplicateIdempotency
        | StorageError::WriteContention => ErrorCategory::Conflict,
        _ => ErrorCategory::Unavailable,
    }
}
