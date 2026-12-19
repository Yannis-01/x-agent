//! 转录流式读取的 Core 侧实现：分块换算、空流 / 错误流，以及「已有全部记录」时的分块流。
//!
//! 契约仓只声明 `ReadChunk` / `ReadStreamParams` / `BoxEntryStream`；真实后端的流式读取按有界缓冲
//! 逐段产出（JSONL 见 `transcript_jsonl::stream`），这里的 [`chunked_entries_stream`] 只服务内存
//! 后端与测试替身：记录已经在内存里，不需要再模拟逐段读取。

use std::pin::Pin;
use std::task::{Context, Poll};
use std::vec::IntoIter;

use futures_core::Stream;

use crate::transcript::transcript::{
    BoxEntryStream, EntryRecord, ReadChunk, ReadDirection, TranscriptError,
};

/// `ReadChunk` 在 Core 侧的解释：条目数上限与落盘字节上限。
pub trait ReadChunkExt {
    /// 每个流项的条目数上限；[`ReadChunk::Bytes`] 与 [`ReadChunk::Full`] 不限条目数。
    fn max_entries(self) -> Option<usize>;

    /// 每个流项的落盘字节上限；[`ReadChunk::Single`] 与 [`ReadChunk::Batch`] 不限字节数。
    fn max_bytes(self) -> Option<usize>;
}

impl ReadChunkExt for ReadChunk {
    fn max_entries(self) -> Option<usize> {
        match self {
            Self::Single => Some(1),
            Self::Batch(entries) => Some(usize::try_from(entries).unwrap_or(usize::MAX).max(1)),
            // 字节封顶或不分块时条目数不设上限。
            Self::Bytes(_) | Self::Full => None,
        }
    }

    fn max_bytes(self) -> Option<usize> {
        match self {
            Self::Single | Self::Batch(_) => None,
            // `Bytes(0)` 表示不设字节上限（全读），与 `Full` 等价。
            Self::Bytes(0) => None,
            Self::Bytes(bytes) => Some(usize::try_from(bytes).unwrap_or(usize::MAX).max(1)),
            Self::Full => None,
        }
    }
}

/// 没有可流出的条目：待落盘会话、文件不存在等「确实没有历史」的情况按空流回答。
pub fn empty_entry_stream<'a>() -> BoxEntryStream<'a> {
    Box::pin(NoItems)
}

/// 读取失败：以一个 `Err` 项给出后结束，不用空流掩盖故障。
pub fn error_entry_stream<'a>(error: TranscriptError) -> BoxEntryStream<'a> {
    Box::pin(OnceError(Some(error)))
}

/// 把已经在内存里的记录按方向与分块方式切成条目流。
///
/// 只用于内存后端与测试替身：记录已经全部在内存里，逐段读取没有收益；真实后端必须按自己的
/// 读路径逐段产出。`ReadChunk::Bytes` 的字节数按条目 JSON 的序列化长度累计（与落盘行长度近似）。
pub fn chunked_entries_stream(
    mut records: Vec<EntryRecord>,
    direction: ReadDirection,
    chunk: ReadChunk,
) -> BoxEntryStream<'static> {
    if matches!(direction, ReadDirection::Backward) {
        records.reverse();
    }
    Box::pin(ChunkedRecords {
        records: records.into_iter(),
        max_entries: chunk.max_entries(),
        max_bytes: chunk.max_bytes(),
    })
}

/// 立即结束的空流。
struct NoItems;

impl Stream for NoItems {
    type Item = Result<Vec<EntryRecord>, TranscriptError>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(None)
    }
}

/// 只产出一个错误项的流。
struct OnceError(Option<TranscriptError>);

impl Stream for OnceError {
    type Item = Result<Vec<EntryRecord>, TranscriptError>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(self.0.take().map(Err))
    }
}

/// 内存记录的分块流。
struct ChunkedRecords {
    records: IntoIter<EntryRecord>,
    max_entries: Option<usize>,
    max_bytes: Option<usize>,
}

impl Stream for ChunkedRecords {
    type Item = Result<Vec<EntryRecord>, TranscriptError>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let mut batch = Vec::new();
        let mut bytes = 0usize;
        while let Some(record) = this.records.next() {
            bytes += serialized_len(&record);
            batch.push(record);
            let by_entries = this.max_entries.is_some_and(|limit| batch.len() >= limit);
            let by_bytes = this.max_bytes.is_some_and(|limit| bytes >= limit);
            if by_entries || by_bytes {
                break;
            }
        }
        if batch.is_empty() {
            Poll::Ready(None)
        } else {
            Poll::Ready(Some(Ok(batch)))
        }
    }
}

/// 条目的近似落盘字节数：`entry` 的紧凑 JSON 长度；序列化不会失败。
fn serialized_len(record: &EntryRecord) -> usize {
    serde_json::to_vec(&record.entry)
        .map(|bytes| bytes.len())
        .unwrap_or(0)
}
