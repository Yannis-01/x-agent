//! Contracts of the `model_selection` unit that live in the contracts repository.

mod catalog;
pub use catalog::{CatalogProviderRead, CatalogRead, DeclaredProviderRead, DeclaredUnavailable};
pub mod events;
pub mod services;
mod session_update;
mod transcript_model;
pub use services::*;
pub use session_update::{SessionModelTarget, SessionUpdateV2};
pub use transcript_model::{
    ModelSync, SessionModelRequest, SessionModelUpdate, SessionModelUpdateFuture,
    SessionRouteFuture, TranscriptModelError, TranscriptModelFuture, TranscriptModelReader,
    TranscriptModelSelect, TranscriptModelSelection, TranscriptModelSelector, TranscriptModelWrite,
    TranscriptModelWriter,
};

/// Cordis transport markers for the model catalog facts from core-contracts.
/// Contributors emit these after publishing their new routing snapshot.
pub struct ModelCatalogUpdatedEvent;
impl cordis_rs::Event for ModelCatalogUpdatedEvent {
    const NAME: &'static str = "model.catalog.updated";
    type Args = core_contracts::ModelCatalogUpdated;
    type Output = ();
}

pub struct ModelCatalogRefreshFinishedEvent;
impl cordis_rs::Event for ModelCatalogRefreshFinishedEvent {
    const NAME: &'static str = "model.catalog.refresh.finished";
    type Args = core_contracts::ModelCatalogRefreshFinished;
    type Output = ();
}
