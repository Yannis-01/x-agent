//! 为维护模式和正常运行提供同一套只读恢复扫描。

use crate::{RecoveryError, RecoveryPluginError, RecoveryServiceError};
use agent_storage_sqlite::{
    RecoveryEvidence, RecoveryReport, SqliteStore, StorageError, StorageResult,
};
use cordis_kernel::{ApplyContext, GenerationCancellation, InjectSpec, Plugin, Service};
use std::{
    convert::Infallible,
    sync::{Arc, Weak},
};

pub struct RecoveryEvidenceService {
    schema: String,
    storage: Weak<SqliteStore>,
    cancellation: GenerationCancellation,
}

impl Service for RecoveryEvidenceService {
    const NAME: &'static str = "codeagent.recovery.evidence";
}

impl RecoveryEvidenceService {
    pub fn scan(&self) -> Result<RecoveryEvidence, RecoveryServiceError> {
        self.read(SqliteStore::scan_recovery_evidence)
    }

    pub fn scan_summary(&self) -> Result<RecoveryReport, RecoveryServiceError> {
        self.read(SqliteStore::scan_recovery)
    }

    fn read<T>(
        &self,
        read: impl FnOnce(&SqliteStore, &str) -> StorageResult<T>,
    ) -> Result<T, RecoveryServiceError> {
        let storage = self
            .storage
            .upgrade()
            .filter(|_| !self.cancellation.is_cancelled())
            .ok_or(RecoveryServiceError::Unavailable)?;
        if let Some(fault) = storage.runtime_fault() {
            return Err(RecoveryError::Storage(StorageError::RuntimeFault(fault)).into());
        }
        Ok(read(&storage, &self.schema).map_err(RecoveryError::from)?)
    }
}

pub struct RecoveryEvidencePlugin;

impl Plugin for RecoveryEvidencePlugin {
    type Config = String;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = RecoveryPluginError;

    fn name(&self) -> &str {
        RecoveryEvidenceService::NAME
    }

    fn prepare(&self, schema: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(schema)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        // 业务恢复会在维护时与 AppService 一起退役，只读证据继续依赖已验证存储。
        InjectSpec::none().require::<SqliteStore>()
    }

    async fn apply(
        &self,
        context: ApplyContext,
        schema: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let storage = context.try_service::<SqliteStore>()?;
        context.provide(Arc::new(RecoveryEvidenceService {
            schema: schema.clone(),
            storage: Arc::downgrade(&storage),
            cancellation: context.cancellation(),
        }))?;
        Ok(())
    }
}
