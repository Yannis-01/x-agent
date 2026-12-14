//! Turn 持久化的纯逻辑：契约迁移映射、接纳计划、阈值快照和错误归类。
//!
//! 这些函数只依赖会话契约、Turn 契约和本插件的存储接口，不读取组合根状态。
//! 组合根负责解析当前代次的服务、模型、凭据和应用协调状态后调用这里。

use crate::storage::{SnapshotTrigger, SqliteStore, StorageError, StorageResult};
use agent_runtime_contracts::{
    AdmissionModel, AdmissionPromotion, AdmissionProvider, AdmissionVersion, TurnAdmissionPlan,
    TurnAdmissionRequest, TurnSnapshot, TurnTransition,
};
use core_contracts::{
    DurableTurnTransition, DurableTurnVersion, TextProviderIdentity, TurnLifecycleError,
    TurnLifecycleErrorKind,
};

/// 阈值快照使用的持久化格式版本。
pub const SNAPSHOT_SCHEMA_VERSION: &str = "v1";

/// 把应用层迁移转换为存储层比较并写入的版本对。
pub fn durable_write(transition: &TurnTransition) -> DurableTurnTransition<'_> {
    DurableTurnTransition {
        turn_id: transition.before.turn_id.as_str(),
        session_id: transition.before.session_id.as_str(),
        before: DurableTurnVersion {
            state: transition.before.state,
            version: transition.before.state_version,
        },
        after: DurableTurnVersion {
            state: transition.after.state,
            version: transition.after.state_version,
        },
    }
}

/// 还原 TurnLifecycleError 中保留的 SQLite 诊断；其他后端只保留稳定类别。
pub fn backend_storage_error(error: TurnLifecycleError) -> StorageError {
    let kind = error.kind();

    // SQLite 诊断沿用原始错误。替换后端的语义只取稳定类别，避免透出驱动详情。
    if let Some(original) = error
        .into_source()
        .and_then(|source| source.downcast::<StorageError>().ok())
    {
        return *original;
    }

    match kind {
        TurnLifecycleErrorKind::IdempotencyConflict => StorageError::DuplicateIdempotency,
        TurnLifecycleErrorKind::StateConflict => StorageError::TurnConflict,
        TurnLifecycleErrorKind::SessionRecoveryRequired => StorageError::SessionRecoveryRequired,
        TurnLifecycleErrorKind::WriteContention => StorageError::WriteContention,
        TurnLifecycleErrorKind::Unavailable => {
            StorageError::Recovery("Turn lifecycle service is unavailable".into())
        }
    }
}

/// 接纳事务使用的版本快照。
pub fn admission_version(turn: &TurnSnapshot) -> AdmissionVersion {
    AdmissionVersion {
        state: turn.state,
        version: turn.state_version,
    }
}

/// 把已解析的接纳输入组装为存储事务计划。
///
/// 模型、Provider 身份和凭据作用域由宿主解析；这里只负责中性计划的结构，
/// 保证 Turn、队首提升、幂等与模型绑定共享同一个事务输入。
pub fn admission_plan<'a>(
    request: TurnAdmissionRequest<'a>,
    turn: &'a TurnSnapshot,
    promotion: Option<&'a TurnTransition>,
    provider: Option<&'a TextProviderIdentity>,
    model: Option<AdmissionModel<'a>>,
    model_credential_scope: Option<&'a str>,
) -> TurnAdmissionPlan<'a> {
    TurnAdmissionPlan {
        request,
        turn_id: turn.turn_id.as_str(),
        version: admission_version(turn),
        promotion: promotion.map(|transition| AdmissionPromotion {
            turn_id: transition.before.turn_id.as_str(),
            session_id: transition.before.session_id.as_str(),
            before: admission_version(&transition.before),
            after: admission_version(&transition.after),
        }),
        model_credential_scope,
        provider: provider.map(|identity| AdmissionProvider {
            plugin_id: identity.plugin_id.as_ref(),
            plugin_version: identity.plugin_version.as_ref(),
            config_digest: identity.config_digest,
        }),
        model,
    }
}

impl SqliteStore {
    /// Turn 迁移提交后按阈值捕获快照。
    ///
    /// 快照失败不回滚已提交的 Turn；调用方按原策略记录告警。
    pub fn capture_turn_transition_snapshot(
        &self,
        transition: &TurnTransition,
    ) -> StorageResult<()> {
        let now = self.current_utc_timestamp()?;
        if self.has_snapshot_commit_notifier() {
            return Ok(());
        }
        let snapshot_id = format!(
            "{}:snapshot:{}",
            transition.after.turn_id, transition.after.state_version
        );
        self.capture_snapshot(
            transition.after.session_id.as_str(),
            &snapshot_id,
            SNAPSHOT_SCHEMA_VERSION,
            SnapshotTrigger::Threshold,
            &now,
        )?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/turn_storage/persistence/tests.rs"]
mod tests;
