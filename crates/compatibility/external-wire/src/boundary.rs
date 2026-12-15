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

/// 反序列化信封。处理入站行时使用 `ParsedFrame` 检查方向和配对信息。
pub fn decode_frame(line: &str) -> Result<JsonRpcFrame, FrameError> {
    Ok(serde_json::from_str(line)?)
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReadFrame {
    Line(Vec<u8>),
    Oversized {
        kind: FrameKind,
        id: Option<u64>,
        limit_bytes: u64,
        read_bytes: u64,
    },
}

/// 按 NDJSON 从通道读出一行一帧。
///
/// 单帧上限含换行。超限时有界地保留帧头，读到换行后返回类别、编号和字节数。空行跳过。
pub struct FrameReader<R> {
    inner: R,
    buffer: Vec<u8>,
    /// `buffer` 前这么多字节已确认没有换行，下次只查新读入的部分。
    scanned: usize,
    /// 正在丢弃一条超限帧时，保留它的前缀。
    discarding: Option<(Vec<u8>, u64)>,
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
    pub async fn next_frame(&mut self) -> Result<Option<ReadFrame>, FrameError> {
        let mut chunk = vec![0_u8; 64 * 1024];
        loop {
            if let Some(offset) = self.buffer[self.scanned..]
                .iter()
                .position(|byte| *byte == b'\n')
            {
                let newline = self.scanned + offset;
                self.scanned = 0;
                let mut line: Vec<u8> = self.buffer.drain(..=newline).collect();
                let line_bytes = line.len() as u64;
                if let Some((mut prefix, discarded)) = self.discarding.take() {
                    extend_header(&mut prefix, &line);
                    return Ok(Some(
                        self.oversized(&prefix, discarded.saturating_add(line_bytes)),
                    ));
                }
                if line.len() > self.limit {
                    return Ok(Some(self.oversized(&line, line_bytes)));
                }
                while line.last().is_some_and(u8::is_ascii_whitespace) {
                    line.pop();
                }
                if line.is_empty() {
                    continue;
                }
                return Ok(Some(ReadFrame::Line(line)));
            }
            self.scanned = self.buffer.len();
            if self.buffer.len() > self.limit || self.discarding.is_some() {
                let (prefix, discarded) = self.discarding.get_or_insert_with(Default::default);
                extend_header(prefix, &self.buffer);
                *discarded = discarded.saturating_add(self.buffer.len() as u64);
                self.buffer.clear();
                self.scanned = 0;
            }
            let read = self.inner.read(&mut chunk).await?;
            if read == 0 {
                let partial = !self.buffer.is_empty() || self.discarding.take().is_some();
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
    fn oversized(&self, prefix: &[u8], read_bytes: u64) -> ReadFrame {
        let (kind, id) = parse_frame_header(prefix);
        ReadFrame::Oversized {
            kind,
            id,
            limit_bytes: self.limit as u64,
            read_bytes,
        }
    }
}

fn extend_header(prefix: &mut Vec<u8>, bytes: &[u8]) {
    let length = bytes.len().min(MAX_FRAME_HEADER_BYTES - prefix.len());
    prefix.extend_from_slice(&bytes[..length]);
}
