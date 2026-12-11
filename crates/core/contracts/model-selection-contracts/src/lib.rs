//! Contracts of the `model_selection` unit that live in the contracts repository.

pub mod services;
mod transcript_model;
pub use services::*;
pub use transcript_model::{
    TranscriptModelError, TranscriptModelFuture, TranscriptModelReader, TranscriptModelSelection,
    TranscriptModelWrite, TranscriptModelWriter,
};
