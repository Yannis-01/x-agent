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
    /// 进程级事实带发布方信封＝「全局发」的声明：每个工作区视图也要读到它。
    /// 旧式记录（信封由账本合成）不落此字段，读取时按 false，读侧行为不变。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub global_delivery: bool,
    /// Optional transport sidecar; never part of the public event or publication digest.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub traceparent: Option<String>,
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
    #[serde(default)]
    global_delivery: bool,
    #[serde(default)]
    traceparent: serde_json::Value,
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
            global_delivery: record.global_delivery,
            traceparent: record.traceparent.as_str().map(str::to_owned),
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

/// 一次批量追加中的一条请求：归属、发布键和发布内容。
#[derive(Clone, Debug)]
pub struct BatchAppend {
    pub workspace: Option<String>,
    pub publication_key: String,
    pub issued_at: i64,
    pub input: EventAppendInput,
}

/// 校验一条公开发布并计算它的去重摘要。
fn publication_digest(
    workspace: &Option<String>,
    publication_key: &str,
    input: &EventAppendInput,
) -> Result<String, JournalError> {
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
    if let Some(envelope) = &input.envelope
        && (envelope.visibility != EnvelopeVisibility::Public
            || envelope.r#type != input.event_type
            || envelope.session_id != input.session_id
            || envelope
                .workspace
                .as_ref()
                .is_some_and(|value| Some(value) != workspace.as_ref())
            || envelope.properties != input.payload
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
            || !envelope.timestamp.ends_with('Z'))
    {
        return Err(JournalError::InvalidPublication);
    }
    let mut digest = format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&(
                workspace,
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
    Ok(digest)
}

/// 由一条已校验的请求构造日志记录；信封缺席时生成规范外层。
fn build_record(
    workspace: Option<String>,
    publication_key: String,
    issued_at: i64,
    digest: String,
    input: EventAppendInput,
    sequence: u64,
    identity: &str,
) -> Result<JournalRecord, JournalError> {
    let timestamp = OffsetDateTime::now_utc();
    // 进程级事实带发布方信封＝全局发：记录显式落标记，读侧按它并入工作区视图。
    let global_delivery = workspace.is_none() && input.envelope.is_some();
    let mut record = JournalRecord {
        workspace: workspace.clone(),
        global_delivery,
        traceparent: None,
        envelope: input.envelope,
        event: ServerEvent {
            id: format!("{identity}:{sequence}"),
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
        envelope.workspace = workspace;
    } else {
        record.envelope = Some(public_envelope(
            &record.event,
            workspace,
            next_event_uuid(timestamp)?,
            timestamp,
        ));
    }
    Ok(record)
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
        let mut results = self.append_batch(vec![BatchAppend {
            workspace,
            publication_key,
            issued_at,
            input,
        }]);
        results.pop().expect("append_batch keeps request count")
    }

    /// 批量追加：一次锁定、连续分配序号、整批一次刷盘。
    ///
    /// 返回值与请求一一对应。无效请求只影响自己；持久化失败影响整批待写请求，
    /// 已存在的发布键（重试命中）仍按去重结果返回。
    pub fn append_batch(
        &self,
        requests: Vec<BatchAppend>,
    ) -> Vec<Result<EventAppendReceipt, JournalError>> {
        self.append_traced_batch(requests.into_iter().map(|r| (r, None)).collect())
    }

    /// Bind the publisher at first commit. Retries (even in one batch) keep the
    /// original context, and readers of pre-tracing records get no context.
    pub fn append_traced_batch(
        &self,
        requests: Vec<(BatchAppend, Option<String>)>,
    ) -> Vec<Result<EventAppendReceipt, JournalError>> {
        let mut results: Vec<Option<Result<EventAppendReceipt, JournalError>>> =
            Vec::with_capacity(requests.len());
        let mut digests = Vec::with_capacity(requests.len());
        for (request, _) in &requests {
            match publication_digest(&request.workspace, &request.publication_key, &request.input) {
                Ok(digest) => {
                    digests.push(digest);
                    results.push(None);
                }
                Err(error) => {
                    digests.push(String::new());
                    results.push(Some(Err(error)));
                }
            }
        }
        let mut storage = self
            .storage
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut records: Vec<JournalRecord> = Vec::new();
        let mut slots: Vec<usize> = Vec::new();
        // 本批次内先占位的发布键：同键同摘要是重试，同键不同摘要是冲突。
        let mut batch_keys: HashMap<String, usize> = HashMap::new();
        // 批内序号从这里连续递增，不再逐条读取 storage 的位置。
        let mut sequence_cursor = storage.position().checked_add(1);
        let mut duplicate_of: Vec<Option<usize>> = vec![None; requests.len()];
        for (index, (request, traceparent)) in requests.into_iter().enumerate() {
            if results[index].is_some() {
                continue;
            }
            if let Some(&first) = batch_keys.get(&request.publication_key) {
                if digests[first] != digests[index] {
                    results[index] = Some(Err(JournalError::PublicationConflict));
                } else {
                    duplicate_of[index] = Some(first);
                }
                continue;
            }
            let existing = match storage.publication(&request.publication_key) {
                Ok(existing) => existing,
                Err(error) => {
                    results[index] = Some(Err(error));
                    continue;
                }
            };
            if let Some(record) = existing {
                if record.publication_digest != digests[index] {
                    results[index] = Some(Err(JournalError::PublicationConflict));
                } else {
                    results[index] = Some(Ok(EventAppendReceipt {
                        event: record.event,
                    }));
                }
                continue;
            }
            if let Err(error) = storage.check_retry_window(request.issued_at) {
                results[index] = Some(Err(error));
                continue;
            }
            // 批内序号连续递增：storage 的位置在整批写入后才推进。
            let Some(sequence) = sequence_cursor else {
                results[index] = Some(Err(JournalError::InvalidPublication));
                continue;
            };
            sequence_cursor = sequence.checked_add(1);
            let mut record = match build_record(
                request.workspace.clone(),
                request.publication_key.clone(),
                request.issued_at,
                digests[index].clone(),
                request.input,
                sequence,
                storage.identity(),
            ) {
                Ok(record) => record,
                Err(error) => {
                    results[index] = Some(Err(error));
                    continue;
                }
            };
            record.traceparent = traceparent;
            batch_keys.insert(request.publication_key, index);
            records.push(record);
            slots.push(index);
        }
        if !records.is_empty() {
            let mut batch_error: Option<String> = None;
            match storage.append(&records).map(|_| storage.position()) {
                Ok(sequence) => {
                    for (position, &slot) in slots.iter().enumerate() {
                        results[slot] = Some(Ok(EventAppendReceipt {
                            event: records[position].event.clone(),
                        }));
                    }
                    let workspaces: HashMap<Option<String>, ()> = records
                        .iter()
                        .map(|record| (record.workspace.clone(), ()))
                        .collect();
                    self.advance_progress(sequence, &workspaces);
                }
                Err(error) => {
                    batch_error = Some(error.to_string());
                    let message = batch_error.clone().unwrap();
                    for &slot in &slots {
                        results[slot] = Some(Err(JournalError::Io(std::io::Error::other(
                            message.clone(),
                        ))));
                    }
                }
            }
            // 批内同键重复与首个请求共命运。
            for (index, duplicate) in duplicate_of.iter().enumerate() {
                let Some(first) = duplicate else {
                    continue;
                };
                if results[index].is_some() {
                    continue;
                }
                match &results[*first] {
                    Some(Ok(receipt)) => {
                        results[index] = Some(Ok(EventAppendReceipt {
                            event: receipt.event.clone(),
                        }));
                    }
                    Some(Err(_)) => {
                        results[index] = Some(Err(JournalError::Io(std::io::Error::other(
                            batch_error.clone().unwrap_or_else(|| "batch append failed".into()),
                        ))));
                    }
                    None => {}
                }
            }
        }
        results
            .into_iter()
            .map(|result| result.expect("every request gets a receipt"))
            .collect()
    }

    /// 推进可读水位并唤醒受影响的订阅视图。
    fn advance_progress(&self, sequence: u64, workspaces: &HashMap<Option<String>, ()>) {
        self.watermark.store(sequence, Ordering::Release);
        let progress = self
            .progress
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if workspaces.contains_key(&None) {
            for sender in progress.values() {
                sender.send_replace(sequence);
            }
        } else {
            for key in std::iter::once(None).chain(workspaces.keys().cloned()) {
                if let Some(sender) = progress.get(&key) {
                    sender.send_replace(sequence);
                }
            }
        }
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
