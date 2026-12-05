//! Read port for selections attached to transcript-backed sessions.

use cordis_rs::Service;
use core_contracts::{ModelRef, SessionId};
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
