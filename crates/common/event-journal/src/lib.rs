mod storage;

use core_contracts::sse_event::{EventAppendInput, EventAppendReceipt, ServerEvent};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

#[derive(Clone, Debug)]
pub struct JournalOptions {
    pub directory: PathBuf,
    pub retention: Duration,
    pub max_bytes: u64,
    pub segment_bytes: u64,
    pub max_records: usize,
}

impl JournalOptions {
    pub fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            retention: Duration::from_secs(24 * 60 * 60),
            max_bytes: 2 * 1024 * 1024 * 1024,
            segment_bytes: 8 * 1024 * 1024,
            max_records: 100_000,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    #[error("event journal unavailable")]
    Io(#[from] std::io::Error),
    #[error("event journal is corrupt")]
    Corrupt,
    #[error("event_cursor_mismatch")]
    CursorMismatch,
    #[error("event_history_expired")]
    HistoryExpired,
    #[error("event publication key conflicts with an accepted publication")]
    PublicationConflict,
    #[error("event publication is outside the retry window")]
    PublicationExpired,
    #[error("invalid event publication")]
    InvalidPublication,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventView {
    pub global: bool,
    pub workspace: Option<String>,
}

impl EventView {
    pub fn workspace(workspace: String) -> Self {
        Self {
            global: false,
            workspace: Some(workspace),
        }
    }

    pub fn global(workspace: Option<String>) -> Self {
        Self {
            global: true,
            workspace,
        }
    }

    fn identity(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(if self.global {
            b"global-v1"
        } else {
            b"scoped-v1"
        });
        if let Some(workspace) = &self.workspace {
            digest.update(workspace.as_bytes());
        }
        format!("{:x}", digest.finalize())
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct JournalRecord {
    pub workspace: Option<String>,
    pub event: ServerEvent,
    publication_key: String,
    publication_digest: String,
    recorded_at: i64,
    issued_at: i64,
}

pub struct EventPage {
    pub records: Vec<JournalRecord>,
    pub position: u64,
    pub high_watermark: u64,
}

pub struct EventJournal {
    identity: String,
    watermark: AtomicU64,
    storage: Mutex<storage::Storage>,
    progress: Mutex<HashMap<EventViewKey, tokio::sync::watch::Sender<u64>>>,
    temporary_directory: Option<tempfile::TempDir>,
}

type EventViewKey = Option<String>;

impl EventJournal {
    pub fn open(options: JournalOptions) -> Result<Self, JournalError> {
        let storage = storage::Storage::open(options)?;
        Ok(Self {
            identity: storage.identity().to_owned(),
            watermark: AtomicU64::new(storage.position()),
            storage: Mutex::new(storage),
            progress: Mutex::default(),
            temporary_directory: None,
        })
    }

    pub fn temporary() -> Result<Self, JournalError> {
        let directory = tempfile::tempdir()?;
        let mut journal = Self::open(JournalOptions::new(directory.path().into()))?;
        journal.temporary_directory = Some(directory);
        Ok(journal)
    }

    pub fn identity(&self) -> String {
        self.identity.clone()
    }

    pub fn position(&self) -> u64 {
        self.watermark.load(Ordering::Acquire)
    }

    pub fn cursor(&self, view: &EventView, position: u64) -> String {
        format!("v1.{}.{}.{position}", self.identity(), view.identity())
    }

    pub fn resolve_cursor(&self, view: &EventView, cursor: &str) -> Result<u64, JournalError> {
        let parts: Vec<_> = cursor.split('.').collect();
        if parts.len() != 4
            || parts[0] != "v1"
            || parts[1] != self.identity()
            || parts[2] != view.identity()
        {
            return Err(JournalError::CursorMismatch);
        }
        let position = parts[3].parse().map_err(|_| JournalError::CursorMismatch)?;
        let mut storage = self
            .storage
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        storage.check_position(position)?;
        Ok(position)
    }

    pub fn subscribe(&self, view: &EventView) -> tokio::sync::watch::Receiver<u64> {
        let mut progress = self
            .progress
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        progress.retain(|_, sender| sender.receiver_count() != 0);
        progress
            .entry(view.workspace.clone())
            .or_insert_with(|| tokio::sync::watch::channel(0).0)
            .subscribe()
    }

    pub fn append(
        &self,
        workspace: Option<String>,
        publication_key: String,
        issued_at: i64,
        input: EventAppendInput,
    ) -> Result<EventAppendReceipt, JournalError> {
        if publication_key.is_empty()
            || publication_key.len() > 512
            || input.event_type.is_empty()
            || input.event_type.len() > 256
            || input.event_type.contains(['\r', '\n', '\0'])
            || input.session_id.is_some() && workspace.is_none()
        {
            return Err(JournalError::InvalidPublication);
        }
        let digest = format!(
            "{:x}",
            Sha256::digest(
                serde_json::to_vec(&(
                    &workspace,
                    &input.event_type,
                    &input.session_id,
                    &input.parent_session_id,
                    &input.payload,
                ))
                .map_err(|_| JournalError::InvalidPublication)?
            )
        );
        let mut storage = self
            .storage
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(record) = storage.publication(&publication_key)? {
            if record.publication_digest != digest {
                return Err(JournalError::PublicationConflict);
            }
            return Ok(EventAppendReceipt {
                event: record.event,
            });
        }
        storage.check_retry_window(issued_at)?;
        let sequence = storage
            .position()
            .checked_add(1)
            .ok_or(JournalError::InvalidPublication)?;
        let record = JournalRecord {
            workspace: workspace.clone(),
            event: ServerEvent {
                id: format!("{}:{sequence}", storage.identity()),
                sequence,
                event_type: input.event_type,
                session_id: input.session_id,
                parent_session_id: input.parent_session_id,
                payload: input.payload,
                created_at: OffsetDateTime::now_utc()
                    .format(&Rfc3339)
                    .map_err(|_| JournalError::InvalidPublication)?,
            },
            publication_key,
            publication_digest: digest,
            recorded_at: OffsetDateTime::now_utc().unix_timestamp(),
            issued_at,
        };
        storage.append(&record)?;
        self.watermark.store(sequence, Ordering::Release);
        let progress = self
            .progress
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(sender) = progress.get(&None) {
            sender.send_replace(sequence);
        }
        if workspace.is_some()
            && let Some(sender) = progress.get(&workspace)
        {
            sender.send_replace(sequence);
        }
        Ok(EventAppendReceipt {
            event: record.event,
        })
    }

    pub fn read(
        &self,
        view: &EventView,
        after: u64,
        limit: usize,
    ) -> Result<EventPage, JournalError> {
        if !view.global && view.workspace.is_none() {
            return Err(JournalError::InvalidPublication);
        }
        let (records, position, high_watermark) = self
            .storage
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .read_plan(view, after, limit.clamp(1, 256))?;
        storage::read_page(records, position, high_watermark)
    }
}
