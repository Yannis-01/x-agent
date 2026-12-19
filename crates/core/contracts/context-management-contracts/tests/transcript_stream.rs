//! Core 侧流式读取的通用实现：`ReadChunkExt` 的分块换算、内存记录分块流与空流 / 错误流。

use std::task::{Context, Poll, Waker};

use context_management_contracts::transcript::{
    BoxEntryStream, EntryRecord, ReadChunk, ReadChunkExt, ReadDirection, TranscriptError,
    chunked_entries_stream, empty_entry_stream, error_entry_stream,
};

/// 同步收齐一条流；内存分块流立即就绪，挂起说明实现多做了调度。
fn collect(mut stream: BoxEntryStream<'_>) -> Vec<Result<Vec<EntryRecord>, TranscriptError>> {
    let mut items = Vec::new();
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        match stream.as_mut().poll_next(&mut cx) {
            Poll::Ready(Some(item)) => items.push(item),
            Poll::Ready(None) => return items,
            Poll::Pending => panic!("in-memory entry stream must make progress immediately"),
        }
    }
}

fn record(revision: u64) -> EntryRecord {
    EntryRecord {
        revision,
        entry: serde_json::json!({ "revision": revision, "payload": "xxxxxxxx" }),
        operation_id: None,
        created_at: 0,
    }
}

fn revisions(batch: &[EntryRecord]) -> Vec<u64> {
    batch.iter().map(|record| record.revision).collect()
}

fn batches(items: Vec<Result<Vec<EntryRecord>, TranscriptError>>) -> Vec<Vec<u64>> {
    items
        .into_iter()
        .map(|item| revisions(&item.expect("stream item")))
        .collect()
}

#[test]
fn single_chunk_is_one_entry_per_item() {
    assert_eq!(ReadChunk::Single.max_entries(), Some(1));
    assert_eq!(ReadChunk::Single.max_bytes(), None);
}

#[test]
fn batch_chunk_is_at_least_one_entry() {
    assert_eq!(ReadChunk::Batch(0).max_entries(), Some(1));
    assert_eq!(ReadChunk::Batch(7).max_entries(), Some(7));
    assert_eq!(ReadChunk::Batch(7).max_bytes(), None);
}

#[test]
fn bytes_chunk_limits_bytes_not_entries() {
    assert_eq!(ReadChunk::Bytes(1024).max_bytes(), Some(1024));
    assert_eq!(ReadChunk::Bytes(1024).max_entries(), None);
}

#[test]
fn zero_bytes_means_unbounded() {
    assert_eq!(ReadChunk::Bytes(0).max_bytes(), None);
    assert_eq!(ReadChunk::Bytes(0).max_entries(), None);
}

#[test]
fn full_chunk_has_no_caps() {
    assert_eq!(ReadChunk::Full.max_entries(), None);
    assert_eq!(ReadChunk::Full.max_bytes(), None);
}

#[test]
fn chunked_stream_yields_one_entry_per_item_in_forward_order() {
    let items = collect(chunked_entries_stream(
        vec![record(1), record(2), record(3)],
        ReadDirection::Forward,
        ReadChunk::Single,
    ));

    assert_eq!(batches(items), vec![vec![1], vec![2], vec![3]]);
}

#[test]
fn chunked_stream_batches_by_count() {
    let items = collect(chunked_entries_stream(
        vec![record(1), record(2), record(3)],
        ReadDirection::Forward,
        ReadChunk::Batch(2),
    ));

    assert_eq!(batches(items), vec![vec![1, 2], vec![3]]);
}

#[test]
fn chunked_stream_batches_by_bytes() {
    // 每条 JSON 都远大于 1 字节：逐条成批。
    let items = collect(chunked_entries_stream(
        vec![record(1), record(2)],
        ReadDirection::Forward,
        ReadChunk::Bytes(1),
    ));
    assert_eq!(batches(items), vec![vec![1], vec![2]]);

    // 上限足够大：一次交完。
    let items = collect(chunked_entries_stream(
        vec![record(1), record(2)],
        ReadDirection::Forward,
        ReadChunk::Bytes(1024 * 1024),
    ));
    assert_eq!(batches(items), vec![vec![1, 2]]);
}

#[test]
fn full_chunk_collects_everything_in_one_batch() {
    let items = collect(chunked_entries_stream(
        vec![record(1), record(2), record(3)],
        ReadDirection::Forward,
        ReadChunk::Full,
    ));

    assert_eq!(batches(items), vec![vec![1, 2, 3]]);
}

#[test]
fn zero_bytes_chunk_collects_everything_in_one_batch() {
    let items = collect(chunked_entries_stream(
        vec![record(1), record(2)],
        ReadDirection::Forward,
        ReadChunk::Bytes(0),
    ));

    assert_eq!(batches(items), vec![vec![1, 2]]);
}

#[test]
fn chunked_stream_reverses_in_backward_direction() {
    let items = collect(chunked_entries_stream(
        vec![record(1), record(2), record(3)],
        ReadDirection::Backward,
        ReadChunk::Batch(2),
    ));

    assert_eq!(batches(items), vec![vec![3, 2], vec![1]]);
}

#[test]
fn chunked_stream_without_records_is_empty() {
    let items = collect(chunked_entries_stream(
        Vec::new(),
        ReadDirection::Forward,
        ReadChunk::Batch(8),
    ));

    assert!(items.is_empty());
}

#[test]
fn empty_entry_stream_ends_immediately() {
    assert!(collect(empty_entry_stream()).is_empty());
}

#[test]
fn error_entry_stream_yields_one_error_then_ends() {
    let items = collect(error_entry_stream(TranscriptError::BackendUnavailable {
        session_id: "s".into(),
    }));

    assert_eq!(items.len(), 1);
    assert!(matches!(
        &items[0],
        Err(TranscriptError::BackendUnavailable { .. })
    ));
}
