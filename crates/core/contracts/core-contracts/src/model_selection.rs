//! 模型选择的共享业务、目录和持久化契约。

use crate::{ModelRef, TurnAdmissionScope};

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
}

pub trait ModelSelectionStore: Send + Sync {
    fn read_session(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<ModelRef>, ModelSelectionError>;

    fn write_session(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
        model: &ModelRef,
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
    fn is_available(&self, model: &ModelRef) -> bool;

    /// Commit a synchronous store write while the model remains registered.
    /// The write must not reenter the catalog.
    fn commit_if_available(
        &self,
        model: &ModelRef,
        commit: ModelSelectionCommit<'_>,
    ) -> Result<(), ModelSelectionError>;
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
}
