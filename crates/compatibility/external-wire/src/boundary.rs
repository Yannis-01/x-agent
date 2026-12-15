//! 生态 sidecar 的边界契约 C-B。
//!
//! 消息类型、方法登记与错误码来自 CodeAgentContracts 的 `boundary-wire`，它与
//! `contracts/boundary/*.schema.json` 逐字节核对；这里负责内核一侧通道上的字节读写：
//! NDJSON 分帧、单帧上限，以及 JSON-RPC 信封的编码与解码。

pub use boundary_wire::*;

use std::fmt;
use tokio::io::{AsyncRead, AsyncReadExt};

/// 通道读写或编解码失败。
#[derive(Debug)]
pub enum FrameError {
    /// 通道读写失败。
    Io(std::io::Error),
    /// 帧不是合法的 JSON-RPC 信封。
    Codec(serde_json::Error),
    /// 待写出的帧（含换行）超过单帧上限。
    TooLarge(usize),
    /// 对端关闭通道时还留着不完整的一帧。
    PartialFrame,
}

impl fmt::Display for FrameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "boundary channel I/O failed: {error}"),
            Self::Codec(error) => write!(
                formatter,
                "boundary frame is not a JSON-RPC envelope: {error}"
            ),
            Self::TooLarge(length) => {
                write!(formatter, "frame exceeds maximum size: {length} bytes")
            }
            Self::PartialFrame => formatter.write_str("partial frame before transport closed"),
        }
    }
}

impl std::error::Error for FrameError {}

impl From<std::io::Error> for FrameError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for FrameError {
    fn from(error: serde_json::Error) -> Self {
        Self::Codec(error)
    }
}

/// 把一帧编码成一行 JSON（不含换行）。加上换行后超过 `limit` 时拒绝。
pub fn encode_frame(frame: &JsonRpcFrame, limit: usize) -> Result<String, FrameError> {
    let line = serde_json::to_string(frame)?;
    let length = line.len().saturating_add(1);
    if length > limit {
        return Err(FrameError::TooLarge(length));
    }
    Ok(line)
}

/// 解码一行 JSON 为信封。读端允许未知字段。
pub fn decode_frame(line: &str) -> Result<JsonRpcFrame, FrameError> {
    Ok(serde_json::from_str(line)?)
}

/// 超限帧丢弃前保留的前缀长度，用来找回复的 `id`。
const OVERSIZED_PREFIX_BYTES: usize = 4096;

/// 按 NDJSON 从通道读出一行一帧。
///
/// 单帧上限按含换行的字节数计。超过上限的帧丢弃到下一个换行；它若是回复（开头能认出顶层 `id`、
/// 没有 `method`），改为交出同一 `id` 的 `INVALID_REQUEST`（`protocol.frame_too_large`）错误回复，在途请求
/// 立即结束。行尾的 `\r`
/// 与空白去掉；空行跳过。
pub struct FrameReader<R> {
    inner: R,
    buffer: Vec<u8>,
    /// `buffer` 前这么多字节已确认没有换行，下次只查新读入的部分。
    scanned: usize,
    /// 正在丢弃一条超限帧时，保留它的前缀。
    discarding: Option<Vec<u8>>,
    limit: usize,
}

impl<R: AsyncRead + Unpin> FrameReader<R> {
    /// 以契约的单帧上限读帧。
    pub fn new(inner: R) -> Self {
        Self::with_limit(inner, MAX_FRAME_BYTES)
    }

    /// 以给定的单帧上限读帧。
    pub fn with_limit(inner: R, limit: usize) -> Self {
        Self {
            inner,
            buffer: Vec::new(),
            scanned: 0,
            discarding: None,
            limit,
        }
    }

    /// 读下一帧。`None` 表示对端已关闭通道。
    pub async fn next_frame(&mut self) -> Result<Option<String>, FrameError> {
        let mut chunk = vec![0_u8; 64 * 1024];
        loop {
            if let Some(offset) = self.buffer[self.scanned..]
                .iter()
                .position(|byte| *byte == b'\n')
            {
                let newline = self.scanned + offset;
                self.scanned = 0;
                let mut line: Vec<u8> = self.buffer.drain(..=newline).collect();
                let oversized = match self.discarding.take() {
                    Some(prefix) => Some(prefix),
                    None if line.len() > self.limit => {
                        line.truncate(OVERSIZED_PREFIX_BYTES);
                        Some(line.clone())
                    }
                    None => None,
                };
                if let Some(prefix) = oversized {
                    if let Some(reply) = oversized_reply(&prefix) {
                        return Ok(Some(reply));
                    }
                    continue;
                }
                while line.last().is_some_and(u8::is_ascii_whitespace) {
                    line.pop();
                }
                if line.is_empty() {
                    continue;
                }
                return Ok(Some(String::from_utf8_lossy(&line).into_owned()));
            }
            self.scanned = self.buffer.len();
            if self.buffer.len() > self.limit {
                if self.discarding.is_none() {
                    self.buffer.truncate(OVERSIZED_PREFIX_BYTES);
                    self.discarding = Some(std::mem::take(&mut self.buffer));
                }
                self.buffer.clear();
                self.scanned = 0;
            } else if self.discarding.is_some() {
                self.buffer.clear();
                self.scanned = 0;
            }
            let read = self.inner.read(&mut chunk).await?;
            if read == 0 {
                let partial = !self.buffer.is_empty() && self.discarding.is_none();
                self.buffer.clear();
                self.scanned = 0;
                return if partial {
                    Err(FrameError::PartialFrame)
                } else {
                    Ok(None)
                };
            }
            self.buffer.extend_from_slice(&chunk[..read]);
        }
    }
}

/// 超限的回复换成同一 `id` 的错误回复；认不出是回复时返回空。
fn oversized_reply(prefix: &[u8]) -> Option<String> {
    let id = leading_reply_id(prefix)?;
    let frame = JsonRpcFrame::error_reply(
        Some(id),
        INVALID_REQUEST,
        "frame exceeds maximum size",
        "protocol.frame_too_large",
    );
    serde_json::to_string(&frame).ok()
}

/// 从一帧开头找顶层的 `"id":<整数>`；开头已出现顶层 `method`（请求或通知）时返回空。
pub fn leading_reply_id(prefix: &[u8]) -> Option<u64> {
    let mut depth = 0_i32;
    let mut in_string = false;
    let mut escaped = false;
    let mut key_start = 0;
    let mut id = None;
    let mut i = 0;
    while i < prefix.len() {
        let byte = prefix[i];
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
                let key = &prefix[key_start..i];
                let rest = &prefix[i + 1..];
                let after = rest.iter().position(|b| !b.is_ascii_whitespace());
                let is_key = depth == 1 && after.is_some_and(|offset| rest[offset] == b':');
                if is_key && key == b"method" {
                    return None;
                }
                if is_key && key == b"id" && id.is_none() {
                    let value = &rest[after.unwrap() + 1..];
                    let value = &value[value.iter().position(|b| !b.is_ascii_whitespace())?..];
                    let digits = value.iter().take_while(|b| b.is_ascii_digit()).count();
                    let end = value.get(digits).copied();
                    if digits > 0 && matches!(end, Some(b',' | b'}' | b' ')) {
                        id = std::str::from_utf8(&value[..digits]).ok()?.parse().ok();
                    }
                }
            }
        } else {
            match byte {
                b'"' => {
                    in_string = true;
                    key_start = i + 1;
                }
                b'{' | b'[' => depth += 1,
                b'}' | b']' => depth -= 1,
                _ => {}
            }
        }
        i += 1;
    }
    id.filter(|id| *id <= MAX_FRAME_ID)
}
