//! Core-local memory domain contracts: types, events and service slots.

mod constants_phase3;
mod events;
mod services;
mod services_phase2;
mod services_phase3;
mod types;
mod types_phase2;
mod types_phase3;

pub use constants_phase3::*;
pub use events::{
    MemoryDeleteEvent, MemoryDeletePayload, MemoryExperienceFeedbackAppliedEvent,
    MemoryExperienceFeedbackAppliedPayload, MemoryExperienceInjectCompletedEvent,
    MemoryExperienceInjectCompletedPayload, MemoryFirstRecallEvent, MemoryFirstRecallPayload,
    MemoryRecallEvent, MemoryRecallPayload, MemorySearchFirstRecallEvent, MemoryWriteEvent,
    MemoryWritePayload,
};
pub use services::{
    MemoryIndex, MemoryIndexApi, MemoryIndexService, MemoryStatsApi, MemoryStatsService,
    MemoryWorkspaceApi, MemoryWorkspaceService, register_index,
};
pub use services_phase2::{
    MemoryAgentsApi, MemoryAgentsService, MemoryExperienceApi, MemoryExperienceService,
    MemoryGlobalApi, MemoryGlobalService, MemoryMigrationApi, MemoryMigrationService,
    MemoryRulesApi, MemoryRulesService,
};
pub use services_phase3::{
    MemoryAutoExperienceApi, MemoryAutoExperienceService, MemoryAutoWorkspaceApi,
    MemoryAutoWorkspaceService, MemoryDreamApi, MemoryDreamService, MemoryEliminateApi,
    MemoryEliminateService,
};
pub use types::*;
pub use types_phase2::*;
pub use types_phase3::*;

// Session SQLite memory storage ports retained from the shared contract crate.
pub use context_management_external_contracts::memory::{
    MemoryScope, MemorySearchCancellation, MemorySearchResult, MemoryStore, MemoryStoreError,
    MemoryWrite,
};
