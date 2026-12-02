//! 应用层负责先记账后派发，并保留未知副作用的执行槽。

pub(crate) mod artifact;
mod effect;
mod files;
mod historical_worker;
mod ledger;
mod recovery;
mod worker;

pub use artifact::ArtifactGateway;
pub(crate) use artifact::{ArtifactPlugin, PreparedArtifactGateway};
pub(crate) use files::MAX_ARTIFACT_BYTES;
pub(crate) use ledger::{EffectLedgerPlugin, EffectLedgerService};
pub(crate) use worker::WorkerArtifactDriver;

use crate::{ServerState, turn_runner::TurnRunnerError};
use codeagent_plugin_agent_runtime_v2::v1::agent_loop::TurnMachine;
use core_contracts::TurnState;
use std::{fs::File, io, path::Path, sync::Arc};

/// 在恢复和凭据准备前拒绝被普通文件或链接占用的托管目录。
pub(crate) fn prepare_artifacts(
    state: &ServerState,
    data_dir: &Path,
    instance_lock: Arc<File>,
) -> io::Result<PreparedArtifactGateway> {
    PreparedArtifactGateway::open(state, data_dir, instance_lock)
}

pub(crate) async fn reconcile_unresolved(
    state: &ServerState,
    machine: &TurnMachine,
) -> Result<bool, TurnRunnerError> {
    let state = state.clone();
    let id = machine.turn_id.clone();
    let version = machine.state_version;
    tokio::task::spawn_blocking(move || {
        // 查询和提交由同一个生命周期绑定处理。提交事务重新核实未确认调用槽。
        if !crate::persistence::has_pending_external_invocation(&state, id.as_str(), version)
            .map_err(TurnRunnerError::Storage)?
        {
            return Ok(false);
        }
        state
            .persist_turn_state(&id, version, TurnState::Reconcile)
            .map_err(TurnRunnerError::Persistence)?;
        Ok(true)
    })
    .await
    .map_err(TurnRunnerError::Background)?
}
