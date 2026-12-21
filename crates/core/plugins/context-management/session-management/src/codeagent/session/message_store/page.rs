//! 消息分段编码：MessagePack（rmp-serde，自描述二进制，支持契约消息中的 Value/untagged）+ 段内长度前缀。

use context_management_contracts::session::Message;

use super::MessageStoreError;

/// 解码消息体字节。
pub(crate) fn decode_message(bytes: &[u8]) -> Result<Message, MessageStoreError> {
    rmp_serde::from_slice(bytes).map_err(|error| MessageStoreError::Codec(error.to_string()))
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
