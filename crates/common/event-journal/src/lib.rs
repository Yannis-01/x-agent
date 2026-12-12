mod storage;

use core_contracts::sse_event::{
    EnvelopeVisibility, EventAppendInput, EventAppendReceipt, PublicEventEnvelope, ServerEvent,
};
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
#[serde(try_from = "StoredRecord")]
pub struct JournalRecord {
    pub workspace: Option<String>,
    pub event: ServerEvent,
    /// 旧记录没有此字段仍能读取；新事实保存规范身份，回放时不重新生成。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_envelope_metadata"
    )]
    pub envelope: Option<PublicEventEnvelope>,
    publication_key: String,
    publication_digest: String,
    recorded_at: i64,
    issued_at: i64,
}

#[derive(Deserialize)]
struct StoredRecord {
    workspace: Option<String>,
    event: ServerEvent,
    #[serde(default)]
    envelope: Option<serde_json::Value>,
    publication_key: String,
    publication_digest: String,
    recorded_at: i64,
    issued_at: i64,
}

impl TryFrom<StoredRecord> for JournalRecord {
    type Error = serde_json::Error;

    fn try_from(record: StoredRecord) -> Result<Self, Self::Error> {
        // 正文只保存一份；读取时补回 properties，兼容先前保存完整外层的记录。
        let envelope = record
            .envelope
            .map(|mut metadata| {
                if let Some(fields) = metadata.as_object_mut() {
                    fields
                        .entry("properties")
                        .or_insert_with(|| record.event.payload.clone());
                }
                serde_json::from_value(metadata)
            })
            .transpose()?;
        Ok(Self {
            workspace: record.workspace,
            event: record.event,
            envelope,
            publication_key: record.publication_key,
            publication_digest: record.publication_digest,
            recorded_at: record.recorded_at,
            issued_at: record.issued_at,
        })
    }
}

fn serialize_envelope_metadata<S: serde::Serializer>(
    envelope: &Option<PublicEventEnvelope>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeMap;
    let Some(envelope) = envelope else {
        return serializer.serialize_none();
    };
    let mut fields = serializer.serialize_map(None)?;
    fields.serialize_entry("uuid", &envelope.uuid)?;
    fields.serialize_entry("type", &envelope.r#type)?;
    fields.serialize_entry("visibility", &envelope.visibility)?;
    fields.serialize_entry("timestamp", &envelope.timestamp)?;
    if let Some(source) = &envelope.source {
        fields.serialize_entry("source", source)?;
    }
    if let Some(session_id) = &envelope.session_id {
        fields.serialize_entry("session_id", session_id)?;
    }
    if let Some(workspace) = &envelope.workspace {
        fields.serialize_entry("workspace", workspace)?;
    }
    if !envelope.meta.is_empty() {
        fields.serialize_entry("meta", &envelope.meta)?;
    }
    fields.serialize_entry("version", &envelope.version)?;
    fields.end()
}

pub struct EventPage {
    pub records: Vec<JournalRecord>,
    pub position: u64,
    pub high_watermark: u64,
}

impl JournalRecord {
    pub fn public_event(&self) -> Result<PublicEventEnvelope, JournalError> {
        if let Some(envelope) = &self.envelope {
            return Ok(envelope.clone());
        }
        let timestamp = OffsetDateTime::parse(&self.event.created_at, &Rfc3339)
            .map_err(|_| JournalError::Corrupt)?;
        let digest = Sha256::digest(self.event.id.as_bytes());
        // 旧事实在不同视图、重复回放和重启后必须得到同一个规范 UUID。
        let mut bytes = [0_u8; 16];
        bytes.copy_from_slice(&digest[..16]);
        bytes[..6]
            .copy_from_slice(&(timestamp.unix_timestamp_nanos() / 1_000_000).to_be_bytes()[10..]);
        bytes[6] = (bytes[6] & 0x0f) | 0x70;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        Ok(public_envelope(
            &self.event,
            self.workspace.clone(),
            uuid_string(bytes),
            timestamp,
        ))
    }
}

fn public_envelope(
    event: &ServerEvent,
    workspace: Option<String>,
    uuid: String,
    timestamp: OffsetDateTime,
) -> PublicEventEnvelope {
    let timestamp = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        timestamp.year(),
        timestamp.month() as u8,
        timestamp.day(),
        timestamp.hour(),
        timestamp.minute(),
        timestamp.second(),
        timestamp.millisecond(),
    );
    let mut envelope =
        PublicEventEnvelope::new(uuid, &event.event_type, timestamp, event.payload.clone())
            .with_visibility(EnvelopeVisibility::Public);
    envelope.session_id = event.session_id.clone();
    envelope.workspace = workspace;
    envelope
}

fn uuid_string(bytes: [u8; 16]) -> String {
    let value = u128::from_be_bytes(bytes);
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        value >> 96,
        (value >> 80) & 0xffff,
        (value >> 64) & 0xffff,
        (value >> 48) & 0xffff,
        value & 0xffff_ffff_ffff
    )
}

fn next_event_uuid(timestamp: OffsetDateTime) -> Result<String, JournalError> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQUENCE
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
            value.checked_add(1).filter(|next| *next < (1_u64 << 42))
        })
        .map_err(|_| JournalError::InvalidPublication)?;
    let millis = u64::try_from(timestamp.unix_timestamp_nanos() / 1_000_000)
        .map_err(|_| JournalError::InvalidPublication)?;
    let process = u64::from(std::process::id());
    // 48 位毫秒时间 + UUIDv7 标记 + 完整进程号 + 42 位计数器，不使用随机数。
    let high = (millis << 16) | (7 << 12) | (process >> 20);
    let low = (2_u64 << 62) | ((process & 0x000f_ffff) << 42) | sequence;
    Ok(uuid_string(
        ((u128::from(high) << 64) | u128::from(low)).to_be_bytes(),
    ))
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
            || !input.payload.is_object()
            || input.session_id.is_some() && workspace.is_none()
        {
            return Err(JournalError::InvalidPublication);
        }
        if let Some(envelope) = &input.envelope {
            if envelope.visibility != EnvelopeVisibility::Public
                || envelope.r#type != input.event_type
                || envelope.session_id != input.session_id
                || envelope
                    .workspace
                    .as_ref()
                    .is_some_and(|value| Some(value) != workspace.as_ref())
                || envelope.properties != input.payload
                || !envelope.properties.is_object()
                || envelope.version != "v1"
                || envelope.uuid.len() != 36
                || !matches!(envelope.uuid.as_bytes().get(14), Some(b'4' | b'7'))
                || !matches!(
                    envelope.uuid.as_bytes().get(19),
                    Some(b'8' | b'9' | b'a' | b'b' | b'A' | b'B')
                )
                || !envelope.uuid.bytes().enumerate().all(|(index, byte)| {
                    if [8, 13, 18, 23].contains(&index) {
                        byte == b'-'
                    } else {
                        byte.is_ascii_hexdigit()
                    }
                })
                || OffsetDateTime::parse(&envelope.timestamp, &Rfc3339).is_err()
                || envelope.timestamp.len() != 24
                || !envelope.timestamp.ends_with('Z')
            {
                return Err(JournalError::InvalidPublication);
            }
        }
        let mut digest = format!(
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
        if let Some(envelope) = &input.envelope {
            digest = format!(
                "{:x}",
                Sha256::digest(
                    serde_json::to_vec(&(&digest, envelope))
                        .map_err(|_| JournalError::InvalidPublication)?
                )
            );
        }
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
        let timestamp = OffsetDateTime::now_utc();
        let mut record = JournalRecord {
            workspace: workspace.clone(),
            envelope: input.envelope,
            event: ServerEvent {
                id: format!("{}:{sequence}", storage.identity()),
                sequence,
                event_type: input.event_type,
                session_id: input.session_id,
                parent_session_id: input.parent_session_id,
                payload: input.payload,
                created_at: timestamp
                    .format(&Rfc3339)
                    .map_err(|_| JournalError::InvalidPublication)?,
            },
            publication_key,
            publication_digest: digest,
            recorded_at: OffsetDateTime::now_utc().unix_timestamp(),
            issued_at,
        };
        if let Some(envelope) = &mut record.envelope {
            envelope.workspace = workspace.clone();
        } else {
            record.envelope = Some(public_envelope(
                &record.event,
                workspace.clone(),
                next_event_uuid(timestamp)?,
                timestamp,
            ));
        }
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
        self.read_bounded(view, after, limit, u64::MAX)
    }

    /// Enforce the caller's page budget before reading payloads from disk.
    pub fn read_bounded(
        &self,
        view: &EventView,
        after: u64,
        limit: usize,
        max_bytes: u64,
    ) -> Result<EventPage, JournalError> {
        if !view.global && view.workspace.is_none() {
            return Err(JournalError::InvalidPublication);
        }
        let (records, position, high_watermark) = self
            .storage
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .read_plan(view, after, limit.clamp(1, 256), max_bytes)?;
        storage::read_page(records, position, high_watermark)
    }
}
