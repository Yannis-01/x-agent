#![allow(dead_code)]

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

use context_management_contracts::memory::{
    DegradeReason, MemoryDeletePayload, MemoryError, MemoryExperienceFeedbackAppliedPayload,
    MemoryExperienceInjectCompletedPayload, MemoryRecallPayload, MemoryStatEntry, MemoryStats,
    MemoryStatsApi, MemoryStatsService, RecallShape,
};

#[derive(Default)]
pub struct FakeStatsState {
    pub stats: MemoryStats,
    pub degraded: Vec<(String, String)>,
}

pub struct FakeStats {
    pub state: Arc<Mutex<FakeStatsState>>,
}

impl FakeStats {
    pub fn service(stats: MemoryStats) -> (Arc<MemoryStatsService>, Arc<Mutex<FakeStatsState>>) {
        let state = Arc::new(Mutex::new(FakeStatsState {
            stats,
            degraded: Vec::new(),
        }));
        let fake = FakeStats {
            state: Arc::clone(&state),
        };
        (Arc::new(MemoryStatsService::new(Box::new(fake))), state)
    }
}

impl MemoryStatsApi for FakeStats {
    fn degrade_memory_stat(
        &self,
        _memory_dir: &str,
        filename: &str,
        _reason: DegradeReason,
    ) -> Result<(), MemoryError> {
        self.state
            .lock()
            .unwrap()
            .degraded
            .push((_memory_dir.to_owned(), filename.to_owned()));
        Ok(())
    }

    fn read_memory_stats(&self, _memory_dir: &str) -> Result<MemoryStats, MemoryError> {
        Ok(self.state.lock().unwrap().stats.clone())
    }

    fn remove_memory_stat(&self, _memory_dir: &str, _filename: &str) -> Result<(), MemoryError> {
        Ok(())
    }

    fn cleanup_orphaned_stats(
        &self,
        _memory_dir: &str,
        _existing_filenames: &HashSet<String>,
    ) -> Result<usize, MemoryError> {
        Ok(0_usize)
    }

    fn merge_archived_stats(&self, _memory_dir: &str) -> Result<usize, MemoryError> {
        Ok(0_usize)
    }

    fn flush_all_buffers(&self) -> Result<(), MemoryError> {
        Ok(())
    }

    fn log_memory_recall_shape(&self, _memory_dir: &str) -> RecallShape {
        RecallShape {
            total_files: 0_u32,
            total_recalls: 0_i64,
            files_with_recalls: 0_u32,
            files_never_recalled: 0_u32,
        }
    }
}

#[derive(Default)]
pub struct FakeEventsState {
    pub recalls: Vec<MemoryRecallPayload>,
    pub injects: Vec<MemoryExperienceInjectCompletedPayload>,
    pub feedback: Vec<MemoryExperienceFeedbackAppliedPayload>,
    pub deletes: Vec<MemoryDeletePayload>,
}

#[derive(Clone, Default)]
pub struct FakeEvents {
    pub state: Arc<Mutex<FakeEventsState>>,
}

impl codeagent_plugin_memory_management::memory_experience::MemoryExperienceEventEmitter
    for FakeEvents
{
    fn emit_recall(&self, payload: MemoryRecallPayload) {
        self.state.lock().unwrap().recalls.push(payload);
    }
    fn emit_inject_completed(&self, payload: MemoryExperienceInjectCompletedPayload) {
        self.state.lock().unwrap().injects.push(payload);
    }
    fn emit_feedback_applied(&self, payload: MemoryExperienceFeedbackAppliedPayload) {
        self.state.lock().unwrap().feedback.push(payload);
    }
    fn emit_delete(&self, payload: MemoryDeletePayload) {
        self.state.lock().unwrap().deletes.push(payload);
    }
}

pub fn stats_entry(filename: &str, low_quality: i32) -> MemoryStats {
    HashMap::from([(
        filename.to_owned(),
        MemoryStatEntry {
            recall_count: 1_i32,
            low_quality_recall_count: low_quality,
            ..MemoryStatEntry::default()
        },
    )])
}
