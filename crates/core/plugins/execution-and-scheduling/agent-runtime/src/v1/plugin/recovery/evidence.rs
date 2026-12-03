use agent_runtime_contracts::services::RecoveryEvidenceServiceBackend;
pub use agent_runtime_contracts::services::{RecoveryEvidenceService, RecoveryServiceError};
// 为维护模式和正常运行提供同一套只读恢复扫描。

use crate::v1::recovery::{RecoveryError, RecoveryPluginError};
use agent_runtime_contracts::recovery::{
    RecoveryEvidence, RecoveryReport, RecoveryStore, RecoveryStoreError,
};
use agent_runtime_contracts::services::RecoveryStoreService as StoreService;
use cordis_plugin_sdk::{GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service};
use std::{
    convert::Infallible,
    sync::{Arc, Weak},
};

struct ManagedRecoveryEvidenceService {
    schema: String,
    storage: Weak<StoreService>,
    cancellation: GenerationCancellation,
}

impl ManagedRecoveryEvidenceService {
    fn read<T>(
        &self,
        read: impl FnOnce(&StoreService, &str) -> Result<T, RecoveryStoreError>,
    ) -> Result<T, RecoveryServiceError> {
        let storage = self
            .storage
            .upgrade()
            .filter(|_| !self.cancellation.is_cancelled())
            .ok_or(RecoveryServiceError::Unavailable)?;
        if let Some(fault) = storage.runtime_fault() {
            return Err(RecoveryError::Storage(RecoveryStoreError::RuntimeFault(fault)).into());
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
        InjectSpec::none().require::<StoreService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        schema: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let storage = context.service_snapshot::<StoreService>()?;
        context.provide(Arc::new(RecoveryEvidenceService::new(
            ManagedRecoveryEvidenceService {
                schema: schema.clone(),
                storage: Arc::downgrade(&storage),
                cancellation: context.cancellation(),
            },
        )))?;
        Ok(())
    }
}

impl RecoveryEvidenceServiceBackend for ManagedRecoveryEvidenceService {
    fn scan(&self) -> Result<RecoveryEvidence, RecoveryServiceError> {
        self.read(StoreService::scan_recovery_evidence)
    }
    fn scan_summary(&self) -> Result<RecoveryReport, RecoveryServiceError> {
        self.read(StoreService::scan_recovery)
    }
}
