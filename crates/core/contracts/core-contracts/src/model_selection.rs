//! 模型选择的共享业务、目录和持久化契约。

use crate::{ModelRef, ModelRouteScope, TurnAdmissionScope};

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ModelSelectionError {
    #[error("session not found")]
    SessionNotFound,
    #[error("model is not available")]
    ModelUnavailable,
    #[error("session does not accept model changes")]
    Conflict,
    #[error("session requires recovery")]
    RecoveryRequired,
    #[error("model selection service is unavailable")]
    Unavailable,
}

#[derive(Debug, Eq, PartialEq)]
pub struct SessionModelChoice {
    pub model: ModelRef,
    /// 接纳事务用此值复核会话选择；旧会话可能只有部署默认。
    pub stored: Option<ModelRef>,
    pub revision: Option<i64>,
}

#[derive(Debug, Eq, PartialEq)]
pub struct StoredModelSelection {
    pub model: ModelRef,
    pub revision: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModelRole {
    Main,
    Small,
    Deep,
    Vl,
    Classifier,
}

#[derive(Clone, Copy)]
pub enum SessionSelectionSource<'a> {
    Manual,
    RestoreDefault {
        expected_personal: Option<&'a ModelRef>,
    },
}

pub trait ModelSelectionStore: Send + Sync {
    fn read_session(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<StoredModelSelection>, ModelSelectionError>;

    fn session_scope(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRouteScope, ModelSelectionError>;

    fn write_session(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
        model: &ModelRef,
        previous_default: Option<&ModelRef>,
        source: SessionSelectionSource<'_>,
    ) -> Result<(), ModelSelectionError>;

    fn read_default(
        &self,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<ModelRef>, ModelSelectionError>;

    fn write_default(
        &self,
        scope: TurnAdmissionScope<'_>,
        model: Option<&ModelRef>,
    ) -> Result<(), ModelSelectionError>;
}

pub type ModelSelectionCommit<'a> = Box<dyn FnOnce() -> Result<(), ModelSelectionError> + 'a>;

pub trait ModelSelectionCatalog: Send + Sync {
    fn deployment_default(&self) -> &ModelRef;
    fn deployment_default_snapshot(&self) -> Option<ModelRef> {
        Some(self.deployment_default().clone())
    }
    fn deployment_default_for(&self, _scope: &ModelRouteScope) -> Option<ModelRef> {
        Some(self.deployment_default().clone())
    }
    fn is_available(&self, model: &ModelRef) -> bool;
    fn is_available_for(&self, _scope: &ModelRouteScope, model: &ModelRef) -> bool {
        self.is_available(model)
    }

    fn role_model(
        &self,
        scope: Option<&ModelRouteScope>,
        _preferred_provider: Option<&str>,
        role: ModelRole,
    ) -> Option<ModelRef> {
        if role == ModelRole::Classifier {
            return None;
        }
        match scope {
            Some(scope) => self
                .deployment_default_for(scope)
                .filter(|model| self.is_available_for(scope, model)),
            None => self
                .deployment_default_snapshot()
                .filter(|model| self.is_available(model)),
        }
    }

    /// Commit a synchronous store write while the model remains registered.
    /// The write must not reenter the catalog.
    fn commit_if_available(
        &self,
        model: &ModelRef,
        commit: ModelSelectionCommit<'_>,
    ) -> Result<(), ModelSelectionError>;
    fn commit_if_available_for(
        &self,
        _scope: &ModelRouteScope,
        model: &ModelRef,
        commit: ModelSelectionCommit<'_>,
    ) -> Result<(), ModelSelectionError> {
        self.commit_if_available(model, commit)
    }
}

pub trait ModelSelectionBackend: Send + Sync {
    fn current(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<SessionModelChoice, ModelSelectionError>;

    fn select_for_session(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
        model: &ModelRef,
    ) -> Result<(), ModelSelectionError>;

    fn restore_default(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError>;

    fn resolve_role(
        &self,
        role: ModelRole,
        session_id: Option<&str>,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError>;

    fn default_preference(
        &self,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<ModelRef>, ModelSelectionError>;

    fn set_default(
        &self,
        scope: TurnAdmissionScope<'_>,
        model: Option<&ModelRef>,
    ) -> Result<(), ModelSelectionError>;

    /// 在创建会话时获取初始选择，由宿主随会话原子保存。
    fn initial_model(&self, scope: TurnAdmissionScope<'_>)
    -> Result<ModelRef, ModelSelectionError>;

    fn initial_model_for(
        &self,
        scope: TurnAdmissionScope<'_>,
        routes: &ModelRouteScope,
    ) -> Result<ModelRef, ModelSelectionError>;
}
