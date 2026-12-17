//! 关键内建插件的离线控制。实例锁覆盖证据读取、选版变更和开机装配。

use super::{
    ReasonCode, StatusFile, backup_status::BackupStatus, lock_data_dir,
    operator_maintenance::verify_store_and_backups, report_status,
};
use codeagent_plugin_session_management::storage::{OperatorMaintenanceProof, SqliteStore};
use serde::Serialize;
use std::{
    io,
    path::Path,
    time::{Duration, Instant},
};

mod ledger;
pub use ledger::{
    Action as BuiltinPersistenceAction, Preview as BuiltinPersistencePreview,
    Target as BuiltinPluginTarget,
};
use ledger::{Command, Ledger, Selection, State};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BuiltinPersistencePhase {
    Enabled,
    Disabled,
    ReattachPending,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct BuiltinPersistenceStatus {
    pub revision: u64,
    pub phase: BuiltinPersistencePhase,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct BuiltinPluginStatus {
    pub target: BuiltinPluginTarget,
    pub revision: u64,
    pub phase: BuiltinPersistencePhase,
}

impl BuiltinPluginStatus {
    fn for_target(target: BuiltinPluginTarget, selection: Selection) -> Self {
        Self {
            target,
            revision: selection.revision,
            phase: match (target == selection.target, selection.state) {
                (true, State::Disabled { .. }) => BuiltinPersistencePhase::Disabled,
                (true, State::ReattachPending { .. }) => BuiltinPersistencePhase::ReattachPending,
                _ => BuiltinPersistencePhase::Enabled,
            },
        }
    }
}

impl From<BuiltinPluginStatus> for BuiltinPersistenceStatus {
    fn from(status: BuiltinPluginStatus) -> Self {
        Self {
            revision: status.revision,
            phase: status.phase,
        }
    }
}

pub fn builtin_persistence_status(data_dir: &Path) -> io::Result<BuiltinPersistenceStatus> {
    builtin_plugin_status(data_dir, BuiltinPluginTarget::Sqlite).map(Into::into)
}

/// 返回指定插件的阶段和整个实例的离线选版修订。
pub fn builtin_plugin_status(
    data_dir: &Path,
    target: BuiltinPluginTarget,
) -> io::Result<BuiltinPluginStatus> {
    let dir = std::path::absolute(data_dir)?;
    let _lease = lock_data_dir(&dir)?;
    let selection = open_ledger(&dir)?.read()?;
    Ok(BuiltinPluginStatus::for_target(target, selection))
}

/// 在原实例锁内读取已确认回执。只返回首次提交的阶段和修订。
pub fn builtin_persistence_receipt(
    data_dir: &Path,
    action: BuiltinPersistenceAction,
    request_id: &str,
) -> io::Result<Option<BuiltinPersistenceStatus>> {
    builtin_plugin_receipt(data_dir, BuiltinPluginTarget::Sqlite, action, request_id)
        .map(|receipt| receipt.map(Into::into))
}

/// 历史回执绑定插件、动作及请求标识，始终返回命令确认时的阶段。
pub fn builtin_plugin_receipt(
    data_dir: &Path,
    target: BuiltinPluginTarget,
    action: BuiltinPersistenceAction,
    request_id: &str,
) -> io::Result<Option<BuiltinPluginStatus>> {
    let dir = std::path::absolute(data_dir)?;
    let _lease = lock_data_dir(&dir)?;
    open_ledger(&dir)?
        .confirmed_receipt(target, action, request_id)
        .map(|receipt| receipt.map(|selection| BuiltinPluginStatus::for_target(target, selection)))
}

pub fn preview_builtin_persistence(
    data_dir: &Path,
    action: BuiltinPersistenceAction,
    request_id: &str,
    expected_revision: u64,
) -> io::Result<BuiltinPersistencePreview> {
    preview_builtin_plugin(
        data_dir,
        BuiltinPluginTarget::Sqlite,
        action,
        request_id,
        expected_revision,
    )
}

pub fn preview_builtin_plugin(
    data_dir: &Path,
    target: BuiltinPluginTarget,
    action: BuiltinPersistenceAction,
    request_id: &str,
    expected_revision: u64,
) -> io::Result<BuiltinPersistencePreview> {
    let dir = std::path::absolute(data_dir)?;
    let _lease = lock_data_dir(&dir)?;
    let ledger = open_ledger(&dir)?;
    let proof = transition_proof(&dir, &ledger, target, action, expected_revision)?;
    ledger.preview(
        Command {
            target,
            action,
            request_id,
            expected_revision,
        },
        &proof,
    )
}

pub fn confirm_builtin_persistence(
    data_dir: &Path,
    action: BuiltinPersistenceAction,
    request_id: &str,
    expected_revision: u64,
    token: &str,
) -> io::Result<BuiltinPersistenceStatus> {
    confirm_builtin_plugin(
        data_dir,
        BuiltinPluginTarget::Sqlite,
        action,
        request_id,
        expected_revision,
        token,
    )
    .map(Into::into)
}

pub fn confirm_builtin_plugin(
    data_dir: &Path,
    target: BuiltinPluginTarget,
    action: BuiltinPersistenceAction,
    request_id: &str,
    expected_revision: u64,
    token: &str,
) -> io::Result<BuiltinPluginStatus> {
    let dir = std::path::absolute(data_dir)?;
    let _lease = lock_data_dir(&dir)?;
    let ledger = open_ledger(&dir)?;
    let command = Command {
        target,
        action,
        request_id,
        expected_revision,
    };
    if let Some(receipt) = ledger.replay(command, token)? {
        return Ok(BuiltinPluginStatus::for_target(target, receipt));
    }
    let proof = transition_proof(&dir, &ledger, target, action, expected_revision)?;
    let receipt = ledger.confirm(command, &proof, token)?;
    report_status(
        &StatusFile::new(&dir),
        ReasonCode::BuiltinPersistenceUnavailable,
    );
    Ok(BuiltinPluginStatus::for_target(target, receipt))
}

fn transition_proof(
    data_dir: &Path,
    ledger: &Ledger,
    target: BuiltinPluginTarget,
    action: BuiltinPersistenceAction,
    revision: u64,
) -> io::Result<OperatorMaintenanceProof> {
    let selection = ledger.read()?;
    if selection.revision != revision {
        return Err(conflict());
    }
    match (action, selection.state) {
        (BuiltinPersistenceAction::Disable, State::Enabled) => {
            primary_proof(&data_dir.join("db/codeagent.sqlite"))
        }
        (BuiltinPersistenceAction::Reattach, State::Disabled { proof })
            if target == selection.target =>
        {
            Ok(proof)
        }
        _ => Err(conflict()),
    }
}

pub(super) struct PendingReattachment {
    target: BuiltinPluginTarget,
    revision: u64,
    proof: OperatorMaintenanceProof,
}

pub(super) struct VerifiedReattachment(PendingReattachment);

pub(super) fn check_startup(
    data_dir: &Path,
    database: &Path,
) -> io::Result<Option<PendingReattachment>> {
    let selection = open_ledger(data_dir)?.read()?;
    match selection.state {
        State::Enabled => Ok(None),
        State::Disabled { .. } => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "the built-in {} plugin is disabled; confirm offline reattachment first",
                selection.target.as_str()
            ),
        )),
        State::ReattachPending { proof } => {
            if primary_proof(database)? != proof {
                return Err(conflict());
            }
            Ok(Some(PendingReattachment {
                target: selection.target,
                revision: selection.revision,
                proof,
            }))
        }
    }
}

impl PendingReattachment {
    pub(super) fn target(&self) -> BuiltinPluginTarget {
        self.target
    }

    pub(super) fn verify(
        self,
        data_dir: &Path,
        store: &SqliteStore,
        backups: &BackupStatus,
    ) -> io::Result<VerifiedReattachment> {
        // 只有已挂载的原主库及其可恢复事实通过校验，才允许确认重新装配。
        verify_store_and_backups(
            store,
            &data_dir.join("backups"),
            backups,
            Instant::now() + Duration::from_secs(10),
        )?;
        let current = store
            .operator_maintenance_proof()
            .map_err(io::Error::other)?;
        if current != self.proof {
            return Err(conflict());
        }
        Ok(VerifiedReattachment(self))
    }
}

impl VerifiedReattachment {
    pub(super) fn commit(self, data_dir: &Path) -> io::Result<()> {
        open_ledger(data_dir)?.complete_reattach(self.0.target, self.0.revision, &self.0.proof)?;
        Ok(())
    }
}

fn open_ledger(directory: &Path) -> io::Result<Ledger> {
    // 使用已加实例锁目录的物理路径，兼容系统提供的路径别名。账本文件仍逐项检查。
    directory.canonicalize().map(|path| Ledger::new(&path))
}

fn primary_proof(path: &Path) -> io::Result<OperatorMaintenanceProof> {
    SqliteStore::read_operator_maintenance_proof(path).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "the existing primary lacks the expected stable maintenance evidence",
        )
    })
}

fn conflict() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "built-in plugin selection or maintenance evidence conflicts",
    )
}
