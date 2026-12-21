//! 消息分段编码：MessagePack（rmp-serde，自描述二进制，支持契约消息中的 Value/untagged）+ 段内长度前缀。

use context_management_contracts::session::{Message, MessageBlock};

use super::MessageStoreError;

/// 解码消息体字节。
/// 简单 user 文本消息的自定义紧凑编码标签；其余消息使用 `0 + MessagePack`。
const TAG_RMP: u8 = 0;
const TAG_USER_TEXT: u8 = 1;

/// 把消息编码到 `out`：简单 user 文本走定长字段的紧凑编码，其余消息回退 MessagePack。
pub(crate) fn encode_message(
    out: &mut Vec<u8>,
    message: &Message,
) -> Result<(), MessageStoreError> {
    if let Some(payload) = simple_user_text(message) {
        out.push(TAG_USER_TEXT);
        write_string(out, payload.id)?;
        write_string(out, payload.uuid)?;
        write_string(out, payload.timestamp)?;
        let count = u32::try_from(payload.texts.len())
            .map_err(|_| MessageStoreError::Codec("message blocks exceed u32".to_owned()))?;
        out.extend_from_slice(&count.to_le_bytes());
        for text in payload.texts {
            write_string(out, text)?;
        }
        return Ok(());
    }
    out.push(TAG_RMP);
    rmp_serde::encode::write(out, message)
        .map_err(|error| MessageStoreError::Codec(error.to_string()))
}

pub(crate) fn decode_message(bytes: &[u8]) -> Result<Message, MessageStoreError> {
    match bytes.split_first() {
        Some((&TAG_RMP, body)) => {
            rmp_serde::from_slice(body).map_err(|error| MessageStoreError::Codec(error.to_string()))
        }
        Some((&TAG_USER_TEXT, body)) => decode_simple_user_text(body),
        _ => Err(MessageStoreError::Codec(
            "unknown stored message encoding".to_owned(),
        )),
    }
}

struct SimpleUserText<'a> {
    id: &'a str,
    uuid: &'a str,
    timestamp: &'a str,
    texts: Vec<&'a str>,
}

fn simple_user_text(message: &Message) -> Option<SimpleUserText<'_>> {
    let Message::User(body) = message else {
        return None;
    };
    let head = &body.head;
    if !head.is_persist
        || head.is_mute
        || !head.meta.is_empty()
        || body.subtype.is_some()
        || body.model_response_id.is_some()
        || body.usage.is_some()
        || body.synthesized
        || body.is_api_error
        || body.stop_reason.is_some()
    {
        return None;
    }
    let mut texts = Vec::with_capacity(body.content.len());
    for block in &body.content {
        match block {
            MessageBlock::Text { text } => texts.push(text.as_str()),
            _ => return None,
        }
    }
    Some(SimpleUserText {
        id: head.id.0.as_str(),
        uuid: head.uuid.as_str(),
        timestamp: head.timestamp.as_str(),
        texts,
    })
}

fn write_string(out: &mut Vec<u8>, value: &str) -> Result<(), MessageStoreError> {
    let len = u32::try_from(value.len())
        .map_err(|_| MessageStoreError::Codec("message field exceeds u32".to_owned()))?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(value.as_bytes());
    Ok(())
}

fn decode_simple_user_text(body: &[u8]) -> Result<Message, MessageStoreError> {
    let mut reader = SliceReader { bytes: body };
    let id = reader.read_string()?;
    let uuid = reader.read_string()?;
    let timestamp = reader.read_string()?;
    let count = reader.read_u32()? as usize;
    let mut content = Vec::with_capacity(count.min(16));
    for _ in 0..count {
        content.push(MessageBlock::Text {
            text: reader.read_string()?,
        });
    }
    if !reader.is_empty() {
        return Err(MessageStoreError::Codec(
            "trailing bytes in stored message".to_owned(),
        ));
    }
    let head = context_management_contracts::session::MessageHead {
        id: context_management_contracts::session::MessageId(id),
        uuid,
        timestamp,
        is_persist: true,
        is_mute: false,
        meta: std::collections::BTreeMap::new(),
    };
    Ok(Message::User(
        context_management_contracts::session::ConversationMessage {
            head,
            subtype: None,
            content,
            model_response_id: None,
            usage: None,
            synthesized: false,
            is_api_error: false,
            stop_reason: None,
        },
    ))
}

struct SliceReader<'a> {
    bytes: &'a [u8],
}

impl<'a> SliceReader<'a> {
    fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    fn read_u32(&mut self) -> Result<u32, MessageStoreError> {
        let raw = self
            .bytes
            .get(..4)
            .ok_or_else(|| MessageStoreError::Codec("truncated message field".to_owned()))?;
        self.bytes = &self.bytes[4..];
        Ok(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
    }

    fn read_string(&mut self) -> Result<String, MessageStoreError> {
        let len = self.read_u32()? as usize;
        let raw = self
            .bytes
            .get(..len)
            .ok_or_else(|| MessageStoreError::Codec("truncated message string".to_owned()))?;
        self.bytes = &self.bytes[len..];
        std::str::from_utf8(raw)
            .map(str::to_owned)
            .map_err(|error| MessageStoreError::Codec(error.to_string()))
    }
}

/// 向段构建缓冲追加一条已编码消息，返回 `(记录起始偏移, 消息体长度)`。
pub(crate) fn append_record(
    segment: &mut Vec<u8>,
    body: &[u8],
) -> Result<(u32, u32), MessageStoreError> {
    let body_len = u32::try_from(body.len())
        .map_err(|_| MessageStoreError::Codec("message body exceeds u32".to_owned()))?;
    let offset = u32::try_from(segment.len())
        .map_err(|_| MessageStoreError::Codec("segment exceeds u32".to_owned()))?;
    segment.extend_from_slice(&body_len.to_le_bytes());
    segment.extend_from_slice(body);
    Ok((offset, body_len))
}

/// 从段字节按槽位偏移/长度切出消息体并解码；长度前缀不匹配视为损坏段。
pub(crate) fn load_record(
    segment: &[u8],
    offset: u32,
    len: u32,
) -> Result<Message, MessageStoreError> {
    let offset = usize::try_from(offset)
        .map_err(|_| MessageStoreError::Codec("offset overflow".to_owned()))?;
    let len =
        usize::try_from(len).map_err(|_| MessageStoreError::Codec("len overflow".to_owned()))?;
    let prefix_end = offset
        .checked_add(4)
        .ok_or_else(|| MessageStoreError::Codec("offset overflow".to_owned()))?;
    let prefix = segment
        .get(offset..prefix_end)
        .ok_or_else(|| MessageStoreError::Codec("segment truncated before record".to_owned()))?;
    let stored_len = u32::from_le_bytes([prefix[0], prefix[1], prefix[2], prefix[3]]);
    if usize::try_from(stored_len).ok() != Some(len) {
        return Err(MessageStoreError::Codec(
            "record length mismatch".to_owned(),
        ));
    }
    let body_end = prefix_end
        .checked_add(len)
        .ok_or_else(|| MessageStoreError::Codec("record end overflow".to_owned()))?;
    let body = segment
        .get(prefix_end..body_end)
        .ok_or_else(|| MessageStoreError::Codec("segment truncated inside record".to_owned()))?;
    decode_message(body)
}

pub(crate) fn simple_user_body_len(
    id: &[u8],
    uuid: &str,
    timestamp: &str,
    text: &str,
) -> Result<usize, MessageStoreError> {
    let total = 1usize
        .checked_add(4)
        .and_then(|value| value.checked_add(id.len()))
        .and_then(|value| value.checked_add(4))
        .and_then(|value| value.checked_add(uuid.len()))
        .and_then(|value| value.checked_add(4))
        .and_then(|value| value.checked_add(timestamp.len()))
        .and_then(|value| value.checked_add(4))
        .and_then(|value| value.checked_add(4))
        .and_then(|value| value.checked_add(text.len()))
        .ok_or_else(|| MessageStoreError::Codec("message body exceeds usize".to_owned()))?;
    if id.len() > u32::MAX as usize
        || uuid.len() > u32::MAX as usize
        || timestamp.len() > u32::MAX as usize
        || text.len() > u32::MAX as usize
    {
        return Err(MessageStoreError::Codec(
            "message field exceeds u32".to_owned(),
        ));
    }
    Ok(total)
}

/// 直接向段缓冲追加标准 user 文本记录，不构造 `Message`/块 Vec。
pub(crate) fn append_simple_user_record(
    segment: &mut Vec<u8>,
    id: &[u8],
    uuid: &str,
    timestamp: &str,
    text: &str,
) -> Result<(u32, u32), MessageStoreError> {
    let body_len = simple_user_body_len(id, uuid, timestamp, text)?;
    let body_len_u32 = u32::try_from(body_len)
        .map_err(|_| MessageStoreError::Codec("message body exceeds u32".to_owned()))?;
    let offset = u32::try_from(segment.len())
        .map_err(|_| MessageStoreError::Codec("segment exceeds u32".to_owned()))?;
    segment.extend_from_slice(&body_len_u32.to_le_bytes());
    segment.push(TAG_USER_TEXT);
    write_bytes(segment, id)?;
    write_string(segment, uuid)?;
    write_string(segment, timestamp)?;
    segment.extend_from_slice(&1_u32.to_le_bytes());
    write_string(segment, text)?;
    Ok((offset, body_len_u32))
}

fn write_bytes(out: &mut Vec<u8>, value: &[u8]) -> Result<(), MessageStoreError> {
    let len = u32::try_from(value.len())
        .map_err(|_| MessageStoreError::Codec("message field exceeds u32".to_owned()))?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(value);
    Ok(())
}
