//! 可信调度器重验当前门禁，在保留原始模型进度和期限的条件下换发审批。

use super::{TurnRunnerError, capture_snapshot, runtime::RuntimeApproval, selected_store};
use crate::{
    ServerState, approval::renewal::Renewal, persistence::durable_write, turn_runner::TurnRunner,
};
use authorization_and_approval_contracts::{ApprovalRenewalReceipt, StoredApprovalCheckpoint};
use codeagent_plugin_agent_runtime::v1::agent_loop::{
    CheckpointSealKey, KernelContext, KernelLimits, KernelModelProvider, KernelTextGateway,
    TurnCheckpoint,
};
use core_contracts::{CallContext, TurnId, TurnState};
use std::time::Instant;
use tokio::{sync::watch, task::spawn_blocking};

impl<P: KernelModelProvider, G: KernelTextGateway> TurnRunner<'_, P, G> {
    pub(crate) async fn renew_expired_approval(
        &self,
        state: &ServerState,
        command: Renewal,
        limits: KernelLimits,
        shutdown: watch::Receiver<bool>,
    ) -> Result<ApprovalRenewalReceipt, TurnRunnerError> {
        let key = self
            .checkpoint_key
            .clone()
            .ok_or(TurnRunnerError::CheckpointKeyRequired)?;
        let owner = state.clone();
        let read_key = key.clone();
        let (command, load) = spawn_blocking(move || {
            let outcome = load(&owner, &command, &read_key)?;
            Ok::<_, TurnRunnerError>((command, outcome))
        })
        .await
        .map_err(TurnRunnerError::Background)??;
        let (record, checkpoint) = match load {
            LoadedRenewal::Replay(receipt) => return Ok(receipt),
            LoadedRenewal::Checkpoint(record, checkpoint) => (record, checkpoint),
        };
        if checkpoint.approval_id().as_str() != command.as_record().previous_approval_id {
            return Err(TurnRunnerError::ContextMismatch);
        }
        let context = renewal_context(limits, &command, &record);
        let (capability, provider) = self
            .kernel
            .approval_capability(&checkpoint, &context)
            .ok_or(TurnRunnerError::ContextMismatch)?;
        let mut authorization = RuntimeApproval::new(&checkpoint, &context, capability, provider)?;
        authorization.require_matches(&checkpoint)?;
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|_| TurnRunnerError::StateUnavailable)?;
        authorization.renew_id(format!("approval-turn-{}", hex::encode(nonce)).into());
        let owner = state.clone();
        let plan = RenewalPlan {
            command,
            record,
            checkpoint,
            key,
            context,
            authorization,
        };
        spawn_blocking(move || plan.commit(&owner, &shutdown))
            .await
            .map_err(TurnRunnerError::Background)?
    }
}

enum LoadedRenewal {
    Replay(ApprovalRenewalReceipt),
    Checkpoint(StoredApprovalCheckpoint, TurnCheckpoint),
}

fn load(
    state: &ServerState,
    command: &Renewal,
    key: &CheckpointSealKey,
) -> Result<LoadedRenewal, TurnRunnerError> {
    let store = selected_store(state)?;
    let command = command.as_record();
    if let Some(receipt) = store
        .replay_renewal(&command)
        .map_err(TurnRunnerError::CheckpointStorage)?
    {
        return Ok(LoadedRenewal::Replay(receipt));
    }
    let record = store
        .renewable_checkpoint(&command)
        .map_err(TurnRunnerError::CheckpointStorage)?
        .ok_or(TurnRunnerError::NotActive)?;
    let checkpoint =
        TurnCheckpoint::decode(key, &record.sealed_json).map_err(TurnRunnerError::Checkpoint)?;
    Ok(LoadedRenewal::Checkpoint(record, checkpoint))
}

fn renewal_context(
    limits: KernelLimits,
    command: &Renewal,
    record: &StoredApprovalCheckpoint,
) -> KernelContext {
    let request_id = command.as_record().request_id;
    // 本处时限只给当前调用设上限。签名检查点仍按原始 Turn 的 deadline 校验。
    let mut call = CallContext::new(
        request_id.into(),
        request_id.into(),
        Instant::now() + limits.turn_timeout,
        record.owner_id.as_str().into(),
    );
    call.session_id = Some(record.session_id.as_str().into());
    call.turn_id = Some(record.turn_id.as_str().into());
    call.workspace_id = Some(record.workspace_id.as_str().into());
    KernelContext { call, limits }
}

struct RenewalPlan {
    command: Renewal,
    record: StoredApprovalCheckpoint,
    checkpoint: TurnCheckpoint,
    key: CheckpointSealKey,
    context: KernelContext,
    authorization: RuntimeApproval,
}

impl RenewalPlan {
    fn commit(
        mut self,
        state: &ServerState,
        shutdown: &watch::Receiver<bool>,
    ) -> Result<ApprovalRenewalReceipt, TurnRunnerError> {
        let store = selected_store(state)?;
        let command = self.command.as_record();
        let mut app = state
            .lock_app()
            .map_err(|_| TurnRunnerError::StateUnavailable)?;
        if shutdown.has_changed().is_err() || *shutdown.borrow() {
            return Err(TurnRunnerError::Shutdown);
        }
        if let Some(receipt) = store
            .replay_renewal(&command)
            .map_err(TurnRunnerError::CheckpointStorage)?
        {
            return Ok(receipt);
        }
        let session = self.record.session_id.as_str().into();
        let turn = TurnId::from(self.record.turn_id.as_str());
        let active = app
            .session(&session)
            .and_then(|session| session.active_turn())
            .filter(|active| active.turn_id == turn)
            .ok_or(TurnRunnerError::NotActive)?;
        let proposed = self.authorization.binding().approval_id;
        self.checkpoint
            .renew_approval(active, &self.context, proposed.into())
            .map_err(TurnRunnerError::Checkpoint)?;
        let sealed = self
            .checkpoint
            .encode(&self.key)
            .map_err(TurnRunnerError::Checkpoint)?;
        let waiting = app.transition_turn_with(
            &turn,
            command.suspended_version,
            TurnState::WaitingApproval,
            |change, _| {
                store
                    .renew_checkpoint(
                        &command,
                        durable_write(change),
                        &self.record,
                        &sealed,
                        self.authorization.request(),
                    )
                    .map_err(TurnRunnerError::CheckpointStorage)
            },
        )?;
        drop(app);
        capture_snapshot(store, &waiting);
        Ok(ApprovalRenewalReceipt {
            approval_id: proposed.to_owned(),
            turn_id: self.record.turn_id,
            turn_state_version: waiting.state_version,
        })
    }
}
