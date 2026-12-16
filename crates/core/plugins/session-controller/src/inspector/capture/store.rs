//! Bounded interaction cache and record state transitions.
//!
//! The cache holds two kinds of entries under one capacity: the Agent Runtime
//! request records and the model service outbound attempts.

use super::attempt::{self, Attempt};
use super::view::{SummaryView, detail_view, summary_view};
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

pub(crate) const MAX_BODY_BYTES: usize = 512 * 1024;
const MAX_CHUNKS: usize = 4000;

pub(crate) fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis())
}

pub(crate) fn truncate(mut bytes: Vec<u8>) -> (Vec<u8>, bool) {
    if bytes.len() <= MAX_BODY_BYTES {
        return (bytes, false);
    }
    bytes.truncate(MAX_BODY_BYTES);
    (bytes, true)
}

pub(crate) fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Request metadata captured before the model transport encodes it.
pub(crate) struct RequestSeed {
    pub(crate) session_id: String,
    pub(crate) run_id: String,
    pub(crate) turn_id: String,
    pub(crate) request_id: String,
    pub(crate) query_source: String,
    pub(crate) provider_id: Option<String>,
    pub(crate) model_id: Option<String>,
    pub(crate) body: Vec<u8>,
    pub(crate) truncated: bool,
}

#[derive(Clone)]
pub(crate) struct ChunkRecord {
    pub(crate) part_id: String,
    pub(crate) field: String,
    pub(crate) chunk: String,
    pub(crate) at_ms: u128,
}

#[derive(Clone)]
pub(crate) struct BlockRecord {
    pub(crate) part_id: String,
    pub(crate) kind: String,
    pub(crate) text: Option<String>,
    pub(crate) signature: Option<String>,
    pub(crate) call_id: Option<String>,
    pub(crate) tool: Option<String>,
    pub(crate) input: Option<Value>,
    pub(crate) started_at_ms: u64,
    pub(crate) ended_at_ms: Option<u64>,
}

pub(crate) struct Record {
    pub(crate) id: u64,
    pub(crate) session_id: String,
    pub(crate) run_id: String,
    pub(crate) turn_id: String,
    pub(crate) request_id: String,
    pub(crate) query_source: String,
    pub(crate) message_id: Option<String>,
    pub(crate) provider_id: Option<String>,
    pub(crate) model_id: Option<String>,
    pub(crate) mode: Option<String>,
    pub(crate) request_body: Vec<u8>,
    pub(crate) request_truncated: bool,
    pub(crate) started_at_ms: u128,
    pub(crate) started: Instant,
    pub(crate) reply_started_at_ms: Option<u128>,
    pub(crate) first_chunk_ms: Option<u128>,
    pub(crate) completed_at_ms: Option<u128>,
    pub(crate) duration_ms: Option<u128>,
    pub(crate) outcome: Option<String>,
    pub(crate) error: Option<String>,
    pub(crate) chunks: Vec<ChunkRecord>,
    pub(crate) blocks: Vec<BlockRecord>,
    pub(crate) response_truncated: bool,
    pub(crate) revision: u64,
    pub(crate) open: bool,
}

impl Record {
    fn new(id: u64, seed: RequestSeed) -> Self {
        Self {
            id,
            session_id: seed.session_id,
            run_id: seed.run_id,
            turn_id: seed.turn_id,
            request_id: seed.request_id,
            query_source: seed.query_source,
            message_id: None,
            provider_id: seed.provider_id,
            model_id: seed.model_id,
            mode: None,
            request_body: seed.body,
            request_truncated: seed.truncated,
            started_at_ms: now_ms(),
            started: Instant::now(),
            reply_started_at_ms: None,
            first_chunk_ms: None,
            completed_at_ms: None,
            duration_ms: None,
            outcome: None,
            error: None,
            chunks: Vec::new(),
            blocks: Vec::new(),
            response_truncated: false,
            revision: 1,
            open: true,
        }
    }

    pub(crate) fn state(&self) -> &str {
        if self.open {
            if self.message_id.is_some() {
                "streaming"
            } else {
                "waiting"
            }
        } else {
            self.outcome.as_deref().unwrap_or("completed")
        }
    }

    pub(crate) fn response_bytes(&self) -> usize {
        self.chunks
            .iter()
            .map(|chunk| chunk.chunk.len())
            .sum::<usize>()
            + self
                .blocks
                .iter()
                .map(|block| {
                    block.text.as_ref().map_or(0, String::len)
                        + block.tool.as_ref().map_or(0, String::len)
                        + block
                            .input
                            .as_ref()
                            .map_or(0, |value| value.to_string().len())
                })
                .sum::<usize>()
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/inspector/store.rs"]
mod tests;

/// Bounded, thread-safe interaction cache shared by listeners and the page.
pub(crate) struct NetworkStore {
    next_id: AtomicU64,
    pub(crate) capacity: usize,
    records: Mutex<VecDeque<Record>>,
    attempts: Mutex<VecDeque<Attempt>>,
}

impl NetworkStore {
    /// Create a cache with the given entry capacity (at least one).
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            next_id: AtomicU64::new(0),
            capacity,
            records: Mutex::new(VecDeque::with_capacity(capacity)),
            attempts: Mutex::new(VecDeque::with_capacity(capacity)),
        }
    }

    /// Allocate the next entry id, shared by both kinds of entries.
    pub(super) fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub(crate) fn records(&self) -> MutexGuard<'_, VecDeque<Record>> {
        self.records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(super) fn attempts(&self) -> MutexGuard<'_, VecDeque<Attempt>> {
        self.attempts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Drop the oldest entries, of either kind, until the shared capacity holds.
    pub(super) fn evict(&self) {
        let mut records = self.records();
        let mut attempts = self.attempts();
        while records.len() + attempts.len() > self.capacity {
            let oldest_is_record = match (records.back(), attempts.back()) {
                (Some(record), Some(attempt)) => {
                    record.started_at_ms <= attempt.started_at_ms.unwrap_or(0)
                }
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };
            if oldest_is_record {
                records.pop_back();
            } else {
                attempts.pop_back();
            }
        }
    }

    /// Create a record when the runtime publishes the request projection.
    pub(crate) fn begin_request(&self, mut seed: RequestSeed) {
        let (body, truncated) = truncate(std::mem::take(&mut seed.body));
        seed.body = body;
        seed.truncated = truncated;
        self.push_record(seed);
    }

    fn push_record(&self, seed: RequestSeed) {
        let record = Record::new(self.next_id(), seed);
        let mut records = self.records();
        records.push_front(record);
        drop(records);
        self.evict();
    }

    /// Attach reply identity when the model starts answering.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn reply_started(
        &self,
        session_id: &str,
        run_id: &str,
        turn_id: &str,
        message_id: &str,
        provider_id: &str,
        model_id: &str,
        mode: &str,
    ) {
        let mut records = self.records();
        let index = records.iter().position(|record| {
            record.session_id == session_id
                && record.run_id == run_id
                && record.turn_id == turn_id
                && record.message_id.is_none()
                && record.open
        });
        let index = match index {
            Some(index) => Some(index),
            None => {
                // A retry has no new ModelRequest phase. Reuse the request payload
                // from the previous attempt and open a fresh record for this attempt.
                let source = records.iter().find(|record| {
                    record.session_id == session_id
                        && record.run_id == run_id
                        && record.turn_id == turn_id
                });
                let Some(source) = source else {
                    return;
                };
                let source = RequestSeed {
                    session_id: source.session_id.clone(),
                    run_id: source.run_id.clone(),
                    turn_id: source.turn_id.clone(),
                    request_id: source.request_id.clone(),
                    query_source: source.query_source.clone(),
                    provider_id: source.provider_id.clone(),
                    model_id: source.model_id.clone(),
                    body: source.request_body.clone(),
                    truncated: source.request_truncated,
                };
                let record = Record::new(self.next_id.fetch_add(1, Ordering::Relaxed) + 1, source);
                records.push_front(record);
                while records.len() > self.capacity {
                    records.pop_back();
                }
                Some(0)
            }
        };
        let Some(index) = index else {
            return;
        };
        let Some(record) = records.get_mut(index) else {
            return;
        };
        record.message_id = Some(message_id.to_owned());
        record.provider_id = Some(provider_id.to_owned());
        record.model_id = Some(model_id.to_owned());
        record.mode = Some(mode.to_owned());
        record.reply_started_at_ms = Some(now_ms());
        record.revision += 1;
    }

    /// Append one streamed chunk.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn chunk(
        &self,
        session_id: &str,
        run_id: &str,
        turn_id: &str,
        message_id: &str,
        part_id: &str,
        field: &str,
        chunk: &str,
    ) {
        let mut records = self.records();
        let record = records.iter_mut().find(|record| {
            record.session_id == session_id
                && record.run_id == run_id
                && record.turn_id == turn_id
                && record.message_id.as_deref() == Some(message_id)
        });
        let Some(record) = record else {
            return;
        };
        if record.chunks.len() >= MAX_CHUNKS || record.response_bytes() >= MAX_BODY_BYTES {
            record.response_truncated = true;
            return;
        }
        if record.first_chunk_ms.is_none() {
            record.first_chunk_ms = Some(record.started.elapsed().as_millis());
        }
        record.chunks.push(ChunkRecord {
            part_id: part_id.to_owned(),
            field: field.to_owned(),
            chunk: chunk.to_owned(),
            at_ms: record.started.elapsed().as_millis(),
        });
        record.revision += 1;
    }

    /// Store or replace one complete content block.
    pub(crate) fn block(&self, record: &mut Record, block: BlockRecord) {
        if record.response_bytes() >= MAX_BODY_BYTES {
            record.response_truncated = true;
            return;
        }
        if let Some(existing) = record
            .blocks
            .iter_mut()
            .find(|existing| existing.part_id == block.part_id)
        {
            *existing = block;
        } else {
            record.blocks.push(block);
        }
        record.revision += 1;
    }

    /// Finish the record when the runtime reports the reply outcome.
    pub(crate) fn completed(
        &self,
        session_id: &str,
        run_id: &str,
        turn_id: &str,
        message_id: &str,
        outcome: &str,
        error: Option<String>,
    ) {
        let mut records = self.records();
        let Some(record) = records.iter_mut().find(|record| {
            record.session_id == session_id
                && record.run_id == run_id
                && record.turn_id == turn_id
                && record.message_id.as_deref() == Some(message_id)
        }) else {
            return;
        };
        record.outcome = Some(outcome.to_owned());
        record.error = error;
        record.completed_at_ms = Some(now_ms());
        record.duration_ms = Some(record.started.elapsed().as_millis());
        record.open = false;
        record.revision += 1;
    }

    /// Drop every cached interaction.
    pub(crate) fn clear(&self) {
        self.records().clear();
        self.attempts().clear();
    }

    pub(crate) fn summaries(&self, query: &str, limit: usize) -> (usize, Vec<SummaryView>) {
        let records = self.records();
        let attempts = self.attempts();
        let total = records.len() + attempts.len();
        let mut views: Vec<SummaryView> = records
            .iter()
            .filter(|record| super::view::matches_query(record, query))
            .map(summary_view)
            .chain(
                attempts
                    .iter()
                    .filter(|attempt| attempt::matches_query(attempt, query))
                    .map(attempt::summary_view),
            )
            .collect();
        views.sort_by(|left, right| {
            right
                .started_at
                .unwrap_or(0)
                .cmp(&left.started_at.unwrap_or(0))
                .then_with(|| right.id.cmp(&left.id))
        });
        views.truncate(limit.clamp(1, 500));
        (total, views)
    }

    pub(crate) fn detail(&self, id: u64) -> Option<Value> {
        if let Some(attempt) = self.attempts().iter().find(|attempt| attempt.id == id) {
            return Some(attempt::detail_view(attempt));
        }
        let records = self.records();
        let record = records.iter().find(|record| record.id == id)?;
        Some(detail_view(record))
    }
}
