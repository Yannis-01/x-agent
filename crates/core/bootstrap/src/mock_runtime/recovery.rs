//! v1 启动恢复的 mock。
//!
//! 恢复扫描与计划应用仍按契约进行；差别是它不再驱动 v1 的 Turn 状态机，而是把
//! 恢复批次交给 mock 应用端口（不提交任何动作）。

pub use agent_runtime_contracts::recovery::{
    RecoverableTurn, RecoveryAction, RecoveryError, RecoveryEvidence, RecoveryPlan, RecoveryReport,
    RecoveryState, RecoveryStore, RecoveryStoreError, RecoveryTarget, StartupState,
};
pub use agent_runtime_contracts::services::{
    AppRecoveryService, RecoveryEvidenceService, RecoveryEvidenceServiceBackend, RecoveryService,
    RecoveryServiceBackend, RecoveryServiceError, RecoveryStoreService,
};

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
    ServiceLookupError,
};
use std::{
    convert::Infallible,
    sync::MutexGuard,
    sync::{Arc, Mutex},
};
use thiserror::Error;

/// 恢复扫描与应用协调器。
#[derive(Clone, Debug)]
pub struct RecoveryCoordinator {
    expected_schema_version: String,
    last_plan: Option<RecoveryPlan>,
}

impl RecoveryCoordinator {
    pub fn new(expected_schema_version: impl Into<String>) -> Self {
        Self {
            expected_schema_version: expected_schema_version.into(),
            last_plan: None,
        }
    }

    pub fn scan(&mut self, store: &dyn RecoveryStore) -> Result<RecoveryPlan, RecoveryError> {
        let (plan, _) = self.load_plan(store)?;
        self.last_plan = Some(plan.clone());
        Ok(plan)
    }

    pub fn synchronize_startup(
        &self,
        store: &dyn RecoveryStore,
    ) -> Result<RecoveryReport, RecoveryStoreError> {
        store.validate_turn_queue()?;
        store.synchronize_session_recovery(&self.expected_schema_version)
    }

    pub fn last_plan(&self) -> Option<&RecoveryPlan> {
        self.last_plan.as_ref()
    }

    pub fn apply_plan(
        &self,
        store: &dyn RecoveryStore,
        plan: &RecoveryPlan,
        app: &mut dyn RecoveryTarget,
    ) -> Result<usize, RecoveryError> {
        let (current_plan, persisted_sessions) = self.load_plan(store)?;
        if *plan != current_plan {
            return Err(RecoveryError::InvalidPlan(
                "plan does not match current persisted recovery state".to_owned(),
            ));
        }
        app.restore_batch(&current_plan, &persisted_sessions)
    }

    fn load_plan(
        &self,
        store: &dyn RecoveryStore,
    ) -> Result<(RecoveryPlan, Vec<String>), RecoveryError> {
        let report = store.scan_recovery(&self.expected_schema_version)?;
        let plan = RecoveryPlan {
            state: if report.state == RecoveryState::Ready {
                StartupState::Ready
            } else {
                StartupState::Maintenance
            },
            sessions_checked: report.sessions_checked,
            actions: build_actions(report.state, &report.recoverable_turns),
            issues: report.issues,
        };
        let session_ids = report
            .last_sequence_by_session
            .into_iter()
            .map(|(session_id, _)| session_id)
            .collect();
        Ok((plan, session_ids))
    }
}

fn build_actions(state: RecoveryState, turns: &[RecoverableTurn]) -> Vec<RecoveryAction> {
    turns
        .iter()
        .map(|turn| {
            if turn.active_invocation_id.is_some() || turn.state == "Reconcile" {
                RecoveryAction::Reconcile {
                    turn_id: turn.turn_id.clone(),
                    session_id: turn.session_id.clone(),
                    state_version: turn.state_version,
                }
            } else if state == RecoveryState::Ready {
                match turn.state.as_str() {
                    "WaitingApproval" => RecoveryAction::AwaitApproval {
                        turn_id: turn.turn_id.clone(),
                        session_id: turn.session_id.clone(),
                        state_version: turn.state_version,
                    },
                    "Running" | "Committing" => RecoveryAction::Reconcile {
                        turn_id: turn.turn_id.clone(),
                        session_id: turn.session_id.clone(),
                        state_version: turn.state_version,
                    },
                    "Recovering" => RecoveryAction::Resume {
                        turn_id: turn.turn_id.clone(),
                        session_id: turn.session_id.clone(),
                        state_version: turn.state_version,
                    },
                    _ => suspend(turn),
                }
            } else {
                suspend(turn)
            }
        })
        .collect()
}

fn suspend(turn: &RecoverableTurn) -> RecoveryAction {
    RecoveryAction::Suspend {
        turn_id: turn.turn_id.clone(),
        session_id: turn.session_id.clone(),
        state_version: turn.state_version,
    }
}

/// 恢复插件的装配错误。
#[derive(Debug, Error)]
pub enum RecoveryPluginError {
    #[error(transparent)]
    Lookup(#[from] ServiceLookupError),
    #[error(transparent)]
    Publish(#[from] ResourceError),
}

struct ManagedRecoveryService {
    coordinator: Mutex<RecoveryCoordinator>,
    app: Arc<AppRecoveryService>,
    storage: Arc<RecoveryStoreService>,
    _cancellation: GenerationCancellation,
}

impl ManagedRecoveryService {
    fn lock(&self) -> Result<MutexGuard<'_, RecoveryCoordinator>, RecoveryServiceError> {
        self.coordinator
            .lock()
            .map_err(|_| RecoveryServiceError::CoordinatorPoisoned)
    }
}

impl RecoveryServiceBackend for ManagedRecoveryService {
    fn scan(&self) -> Result<RecoveryPlan, RecoveryServiceError> {
        let mut coordinator = self.lock()?;
        Ok(coordinator.scan(self.storage.as_ref())?)
    }

    fn synchronize_startup(&self) -> Result<RecoveryReport, RecoveryServiceError> {
        let coordinator = self.lock()?;
        coordinator
            .synchronize_startup(self.storage.as_ref())
            .map_err(RecoveryError::from)
            .map_err(RecoveryServiceError::from)
    }

    fn last_plan(&self) -> Result<Option<RecoveryPlan>, RecoveryServiceError> {
        let coordinator = self.lock()?;
        Ok(coordinator.last_plan().cloned())
    }

    fn apply_plan(&self, plan: &RecoveryPlan) -> Result<usize, RecoveryServiceError> {
        let mut app = self.app.as_ref().clone();
        let coordinator = self.lock()?;
        Ok(coordinator.apply_plan(self.storage.as_ref(), plan, &mut app)?)
    }
}

/// 把应用状态和存储挂载为恢复服务。
#[derive(Default)]
pub struct RecoveryPlugin;

impl RecoveryPlugin {
    pub const fn new() -> Self {
        Self
    }
}

impl Plugin for RecoveryPlugin {
    type Config = String;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = RecoveryPluginError;

    fn name(&self) -> &str {
        RecoveryService::NAME
    }

    fn prepare(&self, schema: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(schema)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<AppRecoveryService>()
            .require::<RecoveryStoreService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        schema: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let app = ctx.service_snapshot::<AppRecoveryService>()?;
        let storage = ctx.service_snapshot::<RecoveryStoreService>()?;
        ctx.provide(Arc::new(RecoveryService::new(ManagedRecoveryService {
            coordinator: Mutex::new(RecoveryCoordinator::new(schema.clone())),
            app,
            storage,
            _cancellation: ctx.cancellation(),
        })))?;
        Ok(())
    }
}

struct ManagedRecoveryEvidenceService {
    schema: String,
    storage: Arc<RecoveryStoreService>,
    _cancellation: GenerationCancellation,
}

impl RecoveryEvidenceServiceBackend for ManagedRecoveryEvidenceService {
    fn scan(&self) -> Result<RecoveryEvidence, RecoveryServiceError> {
        self.storage
            .scan_recovery_evidence(&self.schema)
            .map_err(RecoveryError::from)
            .map_err(RecoveryServiceError::from)
    }

    fn scan_summary(&self) -> Result<RecoveryReport, RecoveryServiceError> {
        self.storage
            .scan_recovery(&self.schema)
            .map_err(RecoveryError::from)
            .map_err(RecoveryServiceError::from)
    }
}

/// 只读恢复证据插件。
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
        InjectSpec::none().require::<RecoveryStoreService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        schema: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let storage = ctx.service_snapshot::<RecoveryStoreService>()?;
        ctx.provide(Arc::new(RecoveryEvidenceService::new(
            ManagedRecoveryEvidenceService {
                schema: schema.clone(),
                storage,
                _cancellation: ctx.cancellation(),
            },
        )))?;
        Ok(())
    }
}
