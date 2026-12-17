//! Ports for selections attached to transcript-backed sessions.

use cordis_rs::Service;
use core_contracts::{ModelRef, ModelRouteScope, SessionId};
use model_access_contracts::ModelSelectionError;
use std::{future::Future, pin::Pin, sync::Arc};

/// An error validating a transcript session or reading its model selection.
#[derive(Debug)]
pub enum TranscriptModelError {
    /// The requested transcript session does not exist.
    SessionNotFound,
    /// The model selection store or its session service is unavailable.
    Unavailable,
}

/// Asynchronous lookup of a transcript session's selected model.
pub type TranscriptModelFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<ModelRef>, TranscriptModelError>> + Send + 'a>>;

/// Resolved by the host using a registered workspace, never a caller-supplied root.
pub type LauncherRouteFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<ModelRouteScope>, ModelSelectionError>> + Send + 'a>>;

/// Reads persisted model selections for transcript-backed sessions.
pub trait TranscriptModelReader: Send + Sync {
    /// Returns the selected model, or `None` for an existing session with no saved selection.
    fn get<'a>(&'a self, session_id: &'a SessionId) -> TranscriptModelFuture<'a>;
}

/// Cordis service for transcript session model lookups.
pub struct TranscriptModelSelection(pub Arc<dyn TranscriptModelReader>);

impl Service for TranscriptModelSelection {
    const NAME: &'static str = "codeagent.model.transcript-model-selection";
}

/// Saves a validated selection for a transcript-backed session.
pub trait TranscriptModelWrite: Send + Sync {
    /// Resolve the initial selection in the authenticated caller's route scope.
    fn initial_model(
        &self,
        _routes: Option<ModelRouteScope>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelRef, ModelSelectionError>> + Send + '_>> {
        Box::pin(async { Err(ModelSelectionError::ModelUnavailable) })
    }

    fn validate(
        &self,
        routes: Option<&ModelRouteScope>,
        model: &ModelRef,
    ) -> Result<(), ModelSelectionError>;

    fn set<'a>(
        &'a self,
        session_id: &'a SessionId,
        model: &'a ModelRef,
    ) -> Pin<Box<dyn Future<Output = Result<(), TranscriptModelError>> + Send + 'a>>;

    /// Writers that also listen for creation must guard against a concurrent switch.
    fn initialize<'a>(
        &'a self,
        session_id: &'a SessionId,
        model: &'a ModelRef,
    ) -> Pin<Box<dyn Future<Output = Result<(), TranscriptModelError>> + Send + 'a>> {
        self.set(session_id, model)
    }
}

/// Cordis service for validating and saving transcript session model selections.
pub struct TranscriptModelWriter(pub Arc<dyn TranscriptModelWrite>);

impl Service for TranscriptModelWriter {
    const NAME: &'static str = "codeagent.model.transcript-model-writer";
}

/// Operations on the effective model of a transcript-backed session.
#[derive(Clone)]
pub enum SessionModelRequest {
    Read,
    Set(ModelRef),
    RestoreDefault,
}

/// Result of syncing defaults after the session choice has been committed.
#[derive(Default, Debug, serde::Serialize)]
pub struct ModelSync {
    pub preference: bool,
    pub user: bool,
    pub project: bool,
}

/// The session is committed before the optional preference sync is attempted.
pub struct SessionModelUpdate {
    pub model: ModelRef,
    pub sync: Option<ModelSync>,
}

pub type SessionModelUpdateFuture<'a> =
    Pin<Box<dyn Future<Output = Result<SessionModelUpdate, ModelSelectionError>> + Send + 'a>>;

pub trait TranscriptModelSelect: Send + Sync {
    /// Apply an authenticated user choice. None restores only this session.
    fn update_session<'a>(
        &'a self,
        id: &'a SessionId,
        caller: Option<ModelRouteScope>,
        target: Option<ModelRef>,
    ) -> SessionModelUpdateFuture<'a>;

    /// For a local launcher session with no durable route, use the recorded creation directory.
    fn launcher_session_routes<'a>(&'a self, _id: &'a SessionId) -> LauncherRouteFuture<'a> {
        Box::pin(async { Ok(None) })
    }

    /// Resolve a project from a native resident session without a durable workspace.
    /// Implementations that cannot authenticate the native client keep the owner scope.
    fn resident_session_routes<'a>(&'a self, _id: &'a SessionId) -> LauncherRouteFuture<'a> {
        Box::pin(async { Ok(None) })
    }

    fn select<'a>(
        &'a self,
        session_id: &'a SessionId,
        routes: Option<ModelRouteScope>,
        request: SessionModelRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ModelRef, ModelSelectionError>> + Send + 'a>>;
}

/// Cordis service for reading, changing, and restoring a transcript session's effective model.
pub struct TranscriptModelSelector(pub Arc<dyn TranscriptModelSelect>);

impl Service for TranscriptModelSelector {
    const NAME: &'static str = "codeagent.model.transcript-model-selector";
}
