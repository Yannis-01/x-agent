//! 会话消息分段存储：消息正文只存一份 MessagePack 字节，追加写固定大小 swap 段文件，
//! 读取通过固定预算内的 mmap 缓存直接切片解码，不复制整段/整页；槽位表只保留定位与索引元数据。

mod page;
mod segments;

use std::fmt;
use std::path::PathBuf;
use std::sync::Mutex;

use context_management_contracts::ORIGINAL_UUID_META;
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::{Message, MessageBlock};

use self::segments::Segments;

/// 单个段文件的目标大小（8MiB，整条消息追加，不拆消息）。
pub(crate) const SEGMENT_SIZE_BYTES: usize = 8 * 1024 * 1024;
/// 每会话 mmap 缓存预算（默认 32MiB）。
pub(crate) const DEFAULT_SWAP_RAM_BUDGET_BYTES: usize = 32 * 1024 * 1024;

pub(crate) type SlotId = u32;
pub(crate) type PageId = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlotKind {
    Transcript,
    Inline,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SlotFlags(u16);

impl SlotFlags {
    const PERSIST: u16 = 1 << 0;
    const MUTE: u16 = 1 << 1;
    const TOOL_USE: u16 = 1 << 2;
    const TOOL_RESULT: u16 = 1 << 3;
    const SKIP_DISPLAY: u16 = 1 << 4;
    const IS_ATTACHMENT: u16 = 1 << 5;
    const IS_ASSISTANT: u16 = 1 << 6;
    const USER_SIDE: u16 = 1 << 7;
    const COMPACT_BOUNDARY: u16 = 1 << 8;
    const IS_USER_MESSAGE: u16 = 1 << 9;
    const ASSISTANT_HAS_TEXT: u16 = 1 << 10;
    const EMPTY_MESSAGE_ID: u16 = 1 << 11;

    pub(crate) fn from_message(message: &Message) -> Self {
        let head = message.head();
        let mut flags = Self::default();
        let original_uuid_anchor = !head.is_persist
            && head
                .meta
                .get(ORIGINAL_UUID_META)
                .and_then(serde_json::Value::as_str)
                .is_some();
        if head.is_persist || original_uuid_anchor {
            flags.0 |= Self::PERSIST;
        }
        if head.is_mute {
            flags.0 |= Self::MUTE;
        }
        if head.id.0.is_empty() {
            flags.0 |= Self::EMPTY_MESSAGE_ID;
        }
        match message {
            Message::System(_) | Message::RevertBoundary(_) => flags.0 |= Self::SKIP_DISPLAY,
            Message::CompactBoundary(_) => {
                flags.0 |= Self::SKIP_DISPLAY | Self::COMPACT_BOUNDARY;
            }
            Message::Attachment(_) | Message::Extension(_) => flags.0 |= Self::IS_ATTACHMENT,
            Message::Assistant(body) => {
                flags.0 |= Self::IS_ASSISTANT;
                if body
                    .content
                    .iter()
                    .any(|block| matches!(block, MessageBlock::Text { .. }))
                {
                    flags.0 |= Self::ASSISTANT_HAS_TEXT;
                }
            }
            Message::User(_) => flags.0 |= Self::USER_SIDE | Self::IS_USER_MESSAGE,
            Message::Tool(_) => flags.0 |= Self::USER_SIDE,
        }
        for block in message.blocks() {
            match block {
                MessageBlock::ToolUse { .. } => flags.0 |= Self::TOOL_USE,
                MessageBlock::ToolResult { .. } => flags.0 |= Self::TOOL_RESULT,
                _ => {}
            }
        }
        flags
    }

    pub(crate) fn is_persist(self) -> bool {
        self.0 & Self::PERSIST != 0
    }

    pub(crate) fn is_mute(self) -> bool {
        self.0 & Self::MUTE != 0
    }

    pub(crate) fn has_tool_use(self) -> bool {
        self.0 & Self::TOOL_USE != 0
    }

    pub(crate) fn has_tool_result(self) -> bool {
        self.0 & Self::TOOL_RESULT != 0
    }

    pub(crate) fn skip_display(self) -> bool {
        self.0 & Self::SKIP_DISPLAY != 0
    }

    pub(crate) fn is_attachment(self) -> bool {
        self.0 & Self::IS_ATTACHMENT != 0
    }

    pub(crate) fn is_assistant(self) -> bool {
        self.0 & Self::IS_ASSISTANT != 0
    }

    pub(crate) fn is_user_side(self) -> bool {
        self.0 & Self::USER_SIDE != 0
    }

    pub(crate) fn has_compact_boundary(self) -> bool {
        self.0 & Self::COMPACT_BOUNDARY != 0
    }

    pub(crate) fn is_user_message(self) -> bool {
        self.0 & Self::IS_USER_MESSAGE != 0
    }

    pub(crate) fn assistant_has_text(self) -> bool {
        self.0 & Self::IS_ASSISTANT != 0 && self.0 & Self::ASSISTANT_HAS_TEXT != 0
    }

    pub(crate) fn empty_message_id(self) -> bool {
        self.0 & Self::EMPTY_MESSAGE_ID != 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SlotMeta {
    pub page: PageId,
    pub offset: u32,
    pub len: u32,
    pub uuid_hash: u64,
    pub message_id_hash: u64,
    pub flags: SlotFlags,
    pub kind: SlotKind,
}

#[derive(Debug)]
pub(crate) enum MessageStoreError {
    Codec(String),
    SwapIo(String),
}

impl MessageStoreError {
    pub(super) fn error_type(&self) -> &'static str {
        match self {
            Self::Codec(_) => "codec",
            Self::SwapIo(_) => "swap_io",
        }
    }
}

impl fmt::Display for MessageStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Codec(reason) => write!(f, "message codec error: {reason}"),
            Self::SwapIo(reason) => write!(f, "message swap error: {reason}"),
        }
    }
}

impl std::error::Error for MessageStoreError {}

struct PageRecord {
    live_count: u32,
    sealed: bool,
}

struct ActivePage {
    id: PageId,
    bytes: Vec<u8>,
}

const SLOT_CHUNK_SIZE: usize = 16 * 1024;

/// 分块槽位元数据表：按 512KiB 块增长，避免大转录冷启动时 Vec 翻倍带来的瞬时双份内存峰值。
struct SlotTable {
    chunks: Vec<Vec<SlotMeta>>,
    len: usize,
}

impl SlotTable {
    fn new() -> Self {
        Self {
            chunks: Vec::new(),
            len: 0,
        }
    }

    fn len(&self) -> usize {
        self.len
    }

    fn push(&mut self, slot: SlotMeta) {
        if self.len % SLOT_CHUNK_SIZE == 0 {
            self.chunks.push(Vec::with_capacity(SLOT_CHUNK_SIZE));
        }
        if let Some(chunk) = self.chunks.last_mut() {
            chunk.push(slot);
        }
        self.len += 1;
    }

    fn get(&self, index: usize) -> Option<&SlotMeta> {
        let chunk = index / SLOT_CHUNK_SIZE;
        let offset = index % SLOT_CHUNK_SIZE;
        self.chunks.get(chunk)?.get(offset)
    }
}

struct StoreState {
    slots: SlotTable,
    pages: Vec<PageRecord>,
    active: Option<ActivePage>,
    segment_size: usize,
    /// 消息编码复用缓冲：避免冷启动逐条分配并释放编码 Vec。
    scratch: Vec<u8>,
}

pub(crate) struct MessageStore {
    state: Mutex<StoreState>,
    segments: Segments,
}

impl MessageStore {
    pub(crate) fn new(swap_dir: PathBuf, ram_budget: usize) -> Self {
        Self::with_page_size(swap_dir, ram_budget, SEGMENT_SIZE_BYTES)
    }

    /// 测试/调用可指定段大小（保留历史方法名 `with_page_size`）。
    pub(crate) fn with_page_size(swap_dir: PathBuf, ram_budget: usize, page_size: usize) -> Self {
        Self {
            state: Mutex::new(StoreState {
                slots: SlotTable::new(),
                pages: Vec::new(),
                active: None,
                segment_size: page_size.max(64),
                scratch: Vec::new(),
            }),
            segments: Segments::new(swap_dir, ram_budget),
        }
    }

    pub(crate) fn swap_dir(&self) -> &PathBuf {
        self.segments.dir()
    }

    pub(crate) fn insert(
        &self,
        message: &Message,
        kind: SlotKind,
    ) -> Result<SlotId, MessageStoreError> {
        self.insert_with_live(message, kind, false)
    }

    pub(crate) fn insert_live(
        &self,
        message: &Message,
        kind: SlotKind,
    ) -> Result<SlotId, MessageStoreError> {
        self.insert_with_live(message, kind, true)
    }

    fn insert_with_live(
        &self,
        message: &Message,
        kind: SlotKind,
        live: bool,
    ) -> Result<SlotId, MessageStoreError> {
        let flags = SlotFlags::from_message(message);
        let (uuid_hash, message_id_hash) = {
            let head = message.head();
            (hash_uuid(&head.uuid), hash_message_id(&head.id.0))
        };
        let mut state = self
            .state
            .lock()
            .map_err(|_| MessageStoreError::SwapIo("message store poisoned".to_owned()))?;
        let mut scratch = std::mem::take(&mut state.scratch);
        scratch.clear();
        if let Err(error) = page::encode_message(&mut scratch, message) {
            state.scratch = scratch;
            return Err(error);
        }
        let result = (|| {
            loop {
                if state.active.is_none() {
                    Self::ensure_active_page(&mut state);
                }
                let needs_roll = state.active.as_ref().is_some_and(|active| {
                    !active.bytes.is_empty()
                        && active
                            .bytes
                            .len()
                            .saturating_add(4)
                            .saturating_add(scratch.len())
                            > state.segment_size
                });
                if needs_roll {
                    self.seal_active(&mut state);
                    continue;
                }
                let Some(active) = state.active.as_mut() else {
                    return Err(MessageStoreError::SwapIo(
                        "active segment not available".to_owned(),
                    ));
                };
                let (offset, body_len) = page::append_record(&mut active.bytes, &scratch)?;
                let page_id = active.id;
                let slot = state.slots.len() as SlotId;
                state.slots.push(SlotMeta {
                    page: page_id,
                    offset,
                    len: body_len,
                    uuid_hash,
                    message_id_hash,
                    flags,
                    kind,
                });
                if live && let Some(page) = state.pages.get_mut(page_id as usize) {
                    page.live_count = page.live_count.saturating_add(1);
                }
                return Ok(slot);
            }
        })();
        state.scratch = scratch;
        result
    }

    /// 标准 user 文本直写（消息标识按字节传入，冷启动历史空 id 可使用栈缓冲 UUID）。
    pub(crate) fn insert_simple_user_text_bytes(
        &self,
        id: &[u8],
        uuid: &str,
        timestamp: &str,
        text: &str,
    ) -> Result<SlotId, MessageStoreError> {
        let body_len = page::simple_user_body_len(id, uuid, timestamp, text)?;
        let record_len = body_len.saturating_add(4);
        let mut flags = SlotFlags::default();
        flags.0 |= SlotFlags::PERSIST | SlotFlags::USER_SIDE | SlotFlags::IS_USER_MESSAGE;
        if id.is_empty() {
            flags.0 |= SlotFlags::EMPTY_MESSAGE_ID;
        }
        let uuid_hash = hash_uuid(uuid);
        let message_id_hash = fnv1a(id);
        let mut state = self
            .state
            .lock()
            .map_err(|_| MessageStoreError::SwapIo("message store poisoned".to_owned()))?;
        loop {
            if state.active.is_none() {
                Self::ensure_active_page(&mut state);
            }
            let needs_roll = state.active.as_ref().is_some_and(|active| {
                !active.bytes.is_empty()
                    && active.bytes.len().saturating_add(record_len) > state.segment_size
            });
            if needs_roll {
                self.seal_active(&mut state);
                continue;
            }
            let Some(active) = state.active.as_mut() else {
                return Err(MessageStoreError::SwapIo(
                    "active segment not available".to_owned(),
                ));
            };
            let (offset, body_len) =
                page::append_simple_user_record(&mut active.bytes, id, uuid, timestamp, text)?;
            let page_id = active.id;
            let slot = state.slots.len() as SlotId;
            state.slots.push(SlotMeta {
                page: page_id,
                offset,
                len: body_len,
                uuid_hash,
                message_id_hash,
                flags,
                kind: SlotKind::Transcript,
            });
            if let Some(page) = state.pages.get_mut(page_id as usize) {
                page.live_count = page.live_count.saturating_add(1);
            }
            return Ok(slot);
        }
    }

    fn ensure_active_page(state: &mut StoreState) {
        if state.active.is_some() {
            return;
        }
        let id = state.pages.len() as PageId;
        state.pages.push(PageRecord {
            live_count: 0,
            sealed: false,
        });
        state.active = Some(ActivePage {
            id,
            bytes: Vec::new(),
        });
    }

    fn seal_active(&self, state: &mut StoreState) {
        let Some(active) = state.active.take() else {
            return;
        };
        if let Some(page) = state.pages.get_mut(active.id as usize) {
            page.sealed = true;
        }
        self.segments.write_segment(active.id, active.bytes);
    }

    pub(crate) fn load(&self, slot: SlotId) -> Result<Message, MessageStoreError> {
        let meta = self
            .slot_meta(slot)
            .ok_or_else(|| MessageStoreError::Codec("slot out of range".to_owned()))?;
        let active_record = {
            let state = self
                .state
                .lock()
                .map_err(|_| MessageStoreError::SwapIo("message store poisoned".to_owned()))?;
            if let Some(active) = state.active.as_ref()
                && active.id == meta.page
            {
                let start = meta.offset as usize;
                let end = start
                    .checked_add(4)
                    .and_then(|value| value.checked_add(meta.len as usize))
                    .ok_or_else(|| MessageStoreError::Codec("slot range overflow".to_owned()))?;
                let record = active.bytes.get(start..end).ok_or_else(|| {
                    MessageStoreError::Codec("active segment range out of bounds".to_owned())
                })?;
                Some(record.to_vec())
            } else {
                None
            }
        };
        if let Some(record) = active_record {
            return page::load_record(&record, 0, meta.len);
        }
        let data = self.segments.load(meta.page)?;
        page::load_record(data.as_slice(), meta.offset, meta.len)
    }

    pub(crate) fn load_many(&self, slots: &[SlotId]) -> Result<Vec<Message>, MessageStoreError> {
        let mut out = Vec::with_capacity(slots.len());
        for &slot in slots {
            out.push(self.load(slot)?);
        }
        Ok(out)
    }

    pub(crate) fn slot_meta(&self, slot: SlotId) -> Option<SlotMeta> {
        self.state
            .lock()
            .ok()
            .and_then(|state| state.slots.get(slot as usize).copied())
    }

    pub(crate) fn slot_count(&self) -> usize {
        self.state
            .lock()
            .map(|state| state.slots.len())
            .unwrap_or(0)
    }

    pub(crate) fn page_count(&self) -> usize {
        self.state
            .lock()
            .map(|state| state.pages.len())
            .unwrap_or(0)
    }

    /// 槽位批量进入/离开当前视图：维护段 live 计数；段不再含 live 槽位时取消 mmap 映射。
    pub(crate) fn set_slots_live(
        &self,
        slots: &[SlotId],
        live: bool,
    ) -> Result<(), MessageStoreError> {
        let mut unmap = Vec::new();
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| MessageStoreError::SwapIo("message store poisoned".to_owned()))?;
            for &slot in slots {
                let meta = state
                    .slots
                    .get(slot as usize)
                    .copied()
                    .ok_or_else(|| MessageStoreError::Codec("slot out of range".to_owned()))?;
                let page_index = meta.page as usize;
                if state.pages.get(page_index).is_none() {
                    return Err(MessageStoreError::Codec("page out of range".to_owned()));
                }
                if live {
                    if let Some(page) = state.pages.get_mut(page_index) {
                        page.live_count = page.live_count.saturating_add(1);
                    }
                } else {
                    let live_count = {
                        let Some(page) = state.pages.get_mut(page_index) else {
                            return Err(MessageStoreError::Codec("page out of range".to_owned()));
                        };
                        page.live_count = page.live_count.saturating_sub(1);
                        page.live_count
                    };
                    if live_count == 0 {
                        let active_is_page = state
                            .active
                            .as_ref()
                            .is_some_and(|active| active.id == meta.page);
                        if active_is_page {
                            self.seal_active(&mut state);
                        }
                        let sealed = state.pages.get(page_index).is_some_and(|page| page.sealed);
                        if sealed && !unmap.contains(&meta.page) {
                            unmap.push(meta.page);
                        }
                    }
                }
            }
        }
        for page_id in unmap {
            self.segments.unmap(page_id);
        }
        Ok(())
    }

    pub(crate) fn set_slot_live(&self, slot: SlotId, live: bool) -> Result<(), MessageStoreError> {
        self.set_slots_live(&[slot], live)
    }

    /// 稳定 FNV-1a 64 位哈希（uuid 锚点索引/槽位元数据用，碰撞通过加载消息精确校验）。
    pub(crate) fn hash_uuid(uuid: &str) -> u64 {
        hash_uuid(uuid)
    }

    pub(crate) fn hash_message_id(id: &str) -> u64 {
        hash_message_id(id)
    }

    #[cfg(test)]
    pub(crate) fn page_is_active(&self, page_id: PageId) -> bool {
        self.state
            .lock()
            .map(|state| {
                state
                    .active
                    .as_ref()
                    .is_some_and(|active| active.id == page_id)
            })
            .unwrap_or(false)
    }

    #[cfg(test)]
    pub(crate) fn page_is_hot(&self, page_id: PageId) -> bool {
        self.page_is_active(page_id) || self.segments.is_mapped(page_id)
    }

    #[cfg(test)]
    pub(crate) fn seal_for_test(&self) {
        if let Ok(mut state) = self.state.lock() {
            self.seal_active(&mut state);
        }
    }

    #[cfg(test)]
    pub(crate) fn mapped_segment_count(&self) -> usize {
        self.segments.mapped_segments()
    }

    #[cfg(test)]
    pub(crate) fn mapped_segment_bytes(&self) -> usize {
        self.segments.mapped_bytes()
    }
}

pub(crate) fn hash_uuid(uuid: &str) -> u64 {
    fnv1a(uuid.as_bytes())
}

pub(crate) fn hash_message_id(id: &str) -> u64 {
    fnv1a(id.as_bytes())
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
#[path = "../../../../tests/unit/codeagent/session/message_store/tests.rs"]
mod tests;
