//! 内建文本模型的持久观测适配层。

use codeagent_plugin_agent_runtime_v2::v1::agent_loop::{
    KernelModelRequest, ModelCallObserver, ObservationFuture, TextBudgetSnapshot,
    TextProviderIdentity,
};
use codeagent_plugin_session_management::storage::{
    ProviderCallResult, ProviderCallStart, SqliteStore, StorageError,
};
use core_contracts::{CallContext, ErrorCategory};
use sha2::{Digest, Sha256};

pub(super) struct TextObservation {
    store: SqliteStore,
    identity: TextProviderIdentity,
}

impl TextObservation {
    pub(super) fn new(store: SqliteStore, identity: TextProviderIdentity) -> Self {
        Self { store, identity }
    }
}

impl ModelCallObserver for TextObservation {
    fn started<'a>(
        &'a self,
        call: &'a CallContext,
        turn_version: i64,
        budget: TextBudgetSnapshot,
        request: &'a KernelModelRequest<'_>,
    ) -> ObservationFuture<'a> {
        Box::pin(async move {
            let scope = CallScope::new(call, turn_version, budget.budget.used_steps)?;
            let workspace = call
                .workspace_id
                .as_ref()
                .ok_or(ErrorCategory::Validation)?
                .to_string();
            let owner = call.subject_id.to_string();
            let request = serde_json::to_vec(&(
                request.messages,
                request.remaining_tokens,
                request.remaining_cost_micros,
            ))
            .map_err(|_| ErrorCategory::Internal)?;
            let digest = format!("{:x}", Sha256::digest(&request));
            let budget_snapshot =
                serde_json::to_string(&budget).map_err(|_| ErrorCategory::Internal)?;
            let store = self.store.clone();
            let identity = self.identity.clone();
            tokio::task::spawn_blocking(move || {
                store.record_text_provider_start(ProviderCallStart {
                    invocation_id: &scope.id,
                    session_id: &scope.session,
                    turn_id: &scope.turn,
                    turn_version,
                    owner_id: &owner,
                    workspace_id: &workspace,
                    plugin_id: identity.plugin_id.as_ref(),
                    plugin_version: identity.plugin_version.as_ref(),
                    config_digest: &hex::encode(identity.config_digest),
                    request_digest: &digest,
                    budget_snapshot: &budget_snapshot,
                })
            })
            .await
            .map_err(|_| ErrorCategory::Unavailable)?
            .map_err(category)
        })
    }

    fn finished<'a>(
        &'a self,
        call: &'a CallContext,
        turn_version: i64,
        step: u32,
        result: Result<(), ErrorCategory>,
        settled_budget: Option<TextBudgetSnapshot>,
    ) -> ObservationFuture<'a> {
        Box::pin(async move {
            let scope = CallScope::new(call, turn_version, step)?;
            let store = self.store.clone();
            tokio::task::spawn_blocking(move || {
                let result = match result {
                    Ok(()) => ProviderCallResult::Completed,
                    Err(ErrorCategory::Cancelled) => ProviderCallResult::Cancelled,
                    Err(error) => ProviderCallResult::Failed(error.code()),
                };
                match settled_budget {
                    Some(snapshot) => {
                        let snapshot = serde_json::to_string(&snapshot)
                            .map_err(|_| ErrorCategory::Internal)?;
                        store.record_text_provider_finish_with_budget(
                            &scope.id,
                            &scope.session,
                            &scope.turn,
                            turn_version,
                            result,
                            &snapshot,
                        )
                    }
                    None => store.record_text_provider_finish(
                        &scope.id,
                        &scope.session,
                        &scope.turn,
                        result,
                    ),
                }
                .map_err(category)
            })
            .await
            .map_err(|_| ErrorCategory::Unavailable)?
        })
    }
}

struct CallScope {
    id: String,
    session: String,
    turn: String,
}

impl CallScope {
    fn new(call: &CallContext, version: i64, step: u32) -> Result<Self, ErrorCategory> {
        let session = call
            .session_id
            .as_ref()
            .ok_or(ErrorCategory::Validation)?
            .to_string();
        let turn = call
            .turn_id
            .as_ref()
            .ok_or(ErrorCategory::Validation)?
            .to_string();
        // 同一 Turn 版本的每个模型步骤只有一个账本位置，重启后的版本产生独立记录。
        let encoded =
            serde_json::to_vec(&(&turn, version, step)).map_err(|_| ErrorCategory::Internal)?;
        let id = format!("text-provider:{:x}", Sha256::digest(encoded));
        Ok(Self { id, session, turn })
    }
}

fn category(error: StorageError) -> ErrorCategory {
    match error {
        StorageError::TurnConflict => ErrorCategory::Conflict,
        _ => ErrorCategory::Unavailable,
    }
}
