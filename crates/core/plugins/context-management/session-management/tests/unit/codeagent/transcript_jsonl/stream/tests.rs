//! `transcript_jsonl::stream` 的单元测试：正向逐行读、反向按块回扫、分块与过滤、格式校验，
//! 以及「取第一批不读整份文件」。

use std::io::{Cursor, Read};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use context_management_contracts::transcript::transcript::{
    EntryRecord, EntryType, ReadChunk, ReadDirection, ReadRange, ReadStreamParams, Revision,
    TranscriptError,
};
use core_contracts::SessionId;

use super::{BackwardBatches, ForwardBatches, READ_BUFFER_BYTES, StreamPlan};

// ---- 构造 ----

fn session() -> SessionId {
    SessionId::from("stream-session")
}

fn path() -> PathBuf {
    PathBuf::from("transcript.jsonl")
}

/// 一条消息条目（默认 `type=user`）：`format` 只在首行给出，`revision` 模拟当前写入端。
fn entry_line(revision: Revision, format: Option<u64>, type_name: &str) -> String {
    let mut value = serde_json::json!({
        "type": type_name,
        "uuid": format!("u-{revision}"),
        "message": { "role": "user", "content": "x" },
        "revision": revision,
    });
    if let Some(format) = format {
        value["format"] = serde_json::json!(format);
    }
    format!("{value}\n")
}

/// `count` 条消息：首行带 `format=2`，其余只有行内修订号。
fn transcript(count: Revision) -> String {
    (0..count)
        .map(|revision| entry_line(revision, (revision == 0).then_some(2), "user"))
        .collect()
}

fn plan(params: ReadStreamParams, chunk: ReadChunk) -> StreamPlan {
    StreamPlan::new(params, chunk)
}

fn forward(bytes: &[u8], params: ReadStreamParams, chunk: ReadChunk) -> ForwardBatches<&[u8]> {
    ForwardBatches::new(bytes, path(), session(), plan(params, chunk), false)
}

fn backward(
    bytes: Vec<u8>,
    params: ReadStreamParams,
    chunk: ReadChunk,
) -> BackwardBatches<Cursor<Vec<u8>>> {
    let len = bytes.len() as u64;
    BackwardBatches::new(
        Cursor::new(bytes),
        len,
        path(),
        session(),
        plan(params, chunk),
        false,
    )
    .expect("fixture is a supported transcript")
}

/// 一条内容为 `payload` 个 `x` 的消息条目：用于构造超过读缓冲的单行。
fn large_entry_line(
    revision: Revision,
    format: Option<u64>,
    payload: usize,
    type_name: &str,
) -> String {
    let mut value = serde_json::json!({
        "type": type_name,
        "uuid": format!("u-{revision}"),
        "message": { "role": "user", "content": "x".repeat(payload) },
        "revision": revision,
    });
    if let Some(format) = format {
        value["format"] = serde_json::json!(format);
    }
    format!("{value}\n")
}

/// 一条 `summary` 条目（现代格式，带行内修订号）。
fn summary_line(revision: Revision, format: Option<u64>) -> String {
    let mut value = serde_json::json!({
        "type": "summary",
        "uuid": format!("s-{revision}"),
        "revision": revision,
    });
    if let Some(format) = format {
        value["format"] = serde_json::json!(format);
    }
    format!("{value}\n")
}

/// 一条 `file-history-snapshot` 条目（现代格式）。
fn snapshot_line(revision: Revision) -> String {
    format!(
        "{{\"type\":\"file-history-snapshot\",\"uuid\":\"f-{revision}\",\"revision\":{revision}}}\n"
    )
}

/// 流出的记录（不压成修订号），用于断言超长行的载荷。
fn records(
    iter: impl Iterator<Item = Result<Vec<EntryRecord>, TranscriptError>>,
) -> Vec<Vec<EntryRecord>> {
    iter.map(|batch| batch.expect("stream item")).collect()
}

fn batches(
    iter: impl Iterator<Item = Result<Vec<EntryRecord>, TranscriptError>>,
) -> Vec<Vec<Revision>> {
    iter.map(|batch| {
        batch
            .expect("stream item")
            .into_iter()
            .map(|record| record.revision)
            .collect()
    })
    .collect()
}

// ---- 正向 ----

#[test]
fn forward_reads_entries_in_file_order() {
    let bytes = transcript(5);
    assert_eq!(
        batches(forward(
            bytes.as_bytes(),
            ReadStreamParams::default(),
            ReadChunk::Single,
        )),
        vec![vec![0], vec![1], vec![2], vec![3], vec![4]],
    );
}

#[test]
fn forward_batches_entries_by_count() {
    let bytes = transcript(5);
    assert_eq!(
        batches(forward(
            bytes.as_bytes(),
            ReadStreamParams::default(),
            ReadChunk::Batch(2),
        )),
        vec![vec![0, 1], vec![2, 3], vec![4]],
    );
}

#[test]
fn forward_batches_entries_by_bytes() {
    let bytes = transcript(5);
    // 每行都超过 1 字节：逐条成批。
    assert_eq!(
        batches(forward(
            bytes.as_bytes(),
            ReadStreamParams::default(),
            ReadChunk::Bytes(1),
        )),
        vec![vec![0], vec![1], vec![2], vec![3], vec![4]],
    );
    // 上限远大于整个文件：一次交完。
    assert_eq!(
        batches(forward(
            bytes.as_bytes(),
            ReadStreamParams::default(),
            ReadChunk::Bytes(1024 * 1024),
        )),
        vec![vec![0, 1, 2, 3, 4]],
    );
}

#[test]
fn forward_applies_range_limit_and_select() {
    let bytes = transcript(5);
    let ranged = ReadStreamParams {
        range: ReadRange {
            from: 2,
            to: Some(3),
            limit: None,
        },
        ..ReadStreamParams::default()
    };
    assert_eq!(
        batches(forward(bytes.as_bytes(), ranged, ReadChunk::Batch(2))),
        vec![vec![2, 3]],
    );

    let limited = ReadStreamParams {
        limit: Some(2),
        ..ReadStreamParams::default()
    };
    assert_eq!(
        batches(forward(bytes.as_bytes(), limited, ReadChunk::Single)),
        vec![vec![0], vec![1]],
    );

    // 只保留 summary：本 fixture 全是 user，过滤后为空。
    let selected = ReadStreamParams {
        select: Some(vec![EntryType::Summary]),
        ..ReadStreamParams::default()
    };
    assert!(batches(forward(bytes.as_bytes(), selected, ReadChunk::Single)).is_empty());
}

#[test]
fn forward_full_chunk_collects_everything_in_one_batch() {
    let bytes = transcript(5);
    assert_eq!(
        batches(forward(
            bytes.as_bytes(),
            ReadStreamParams::default(),
            ReadChunk::Full,
        )),
        vec![vec![0, 1, 2, 3, 4]],
    );
}

#[test]
fn forward_zero_bytes_collects_everything_in_one_batch() {
    let bytes = transcript(5);
    assert_eq!(
        batches(forward(
            bytes.as_bytes(),
            ReadStreamParams::default(),
            ReadChunk::Bytes(0),
        )),
        vec![vec![0, 1, 2, 3, 4]],
    );
}

#[test]
fn forward_rejects_an_unsupported_format() {
    let bytes = entry_line(0, Some(1), "user");
    let items: Vec<_> = forward(
        bytes.as_bytes(),
        ReadStreamParams::default(),
        ReadChunk::Single,
    )
    .collect();

    assert_eq!(items.len(), 1);
    assert!(matches!(
        items[0],
        Err(TranscriptError::BackendError { .. })
    ));
}

#[test]
fn forward_skips_corrupt_lines_and_a_partial_tail() {
    let mut bytes = transcript(2);
    bytes.push_str("not json\n");
    bytes.push_str(&entry_line(2, None, "user"));
    // 末尾去掉换行：半行丢弃，只保留前 2 条可解析记录。
    bytes.pop();
    assert_eq!(
        batches(forward(
            bytes.as_bytes(),
            ReadStreamParams::default(),
            ReadChunk::Batch(8),
        )),
        vec![vec![0, 1]],
    );
}

/// 分块推进不整份读入：取到第一批时只消费了有限的字节。
#[test]
fn forward_does_not_read_the_whole_file_for_the_first_batch() {
    const LINES: usize = 200;
    let bytes = transcript(LINES as Revision);
    let total = bytes.len();

    struct Counting<R> {
        inner: R,
        read: Arc<AtomicUsize>,
    }

    impl<R: Read> Read for Counting<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let read = self.inner.read(buf)?;
            self.read.fetch_add(read, Ordering::SeqCst);
            Ok(read)
        }
    }

    let read = Arc::new(AtomicUsize::new(0));
    let counting = Counting {
        inner: Cursor::new(bytes.as_bytes()),
        read: Arc::clone(&read),
    };
    let reader = std::io::BufReader::with_capacity(64, counting);
    let mut stream = ForwardBatches::new(
        reader,
        path(),
        session(),
        plan(ReadStreamParams::default(), ReadChunk::Single),
        false,
    );
    let first = stream
        .next()
        .expect("first batch")
        .expect("first batch is ok");
    assert_eq!(first.len(), 1);
    drop(stream);

    let consumed = read.load(Ordering::SeqCst);
    assert!(consumed > 0, "缓冲区必须读出第一批所在的字节");
    assert!(
        consumed < total / 2,
        "取第一批不得读完整个文件：consumed={consumed}, total={total}"
    );
}

// ---- 反向 ----

#[test]
fn backward_reads_entries_in_reverse_order() {
    assert_eq!(
        batches(backward(
            transcript(5).into_bytes(),
            ReadStreamParams::default(),
            ReadChunk::Single,
        )),
        vec![vec![4], vec![3], vec![2], vec![1], vec![0]],
    );
}

#[test]
fn backward_batches_by_count_and_applies_limit() {
    assert_eq!(
        batches(backward(
            transcript(5).into_bytes(),
            ReadStreamParams::default(),
            ReadChunk::Batch(2),
        )),
        vec![vec![4, 3], vec![2, 1], vec![0]],
    );

    let limited = ReadStreamParams {
        limit: Some(3),
        direction: ReadDirection::Backward,
        ..ReadStreamParams::default()
    };
    assert_eq!(
        batches(backward(
            transcript(5).into_bytes(),
            limited,
            ReadChunk::Single,
        )),
        vec![vec![4], vec![3], vec![2]],
    );
}

#[test]
fn backward_full_chunk_collects_everything_in_one_batch() {
    assert_eq!(
        batches(backward(
            transcript(5).into_bytes(),
            ReadStreamParams {
                direction: ReadDirection::Backward,
                ..ReadStreamParams::default()
            },
            ReadChunk::Full,
        )),
        vec![vec![4, 3, 2, 1, 0]],
    );
}

#[test]
fn backward_applies_range() {
    let ranged = ReadStreamParams {
        range: ReadRange {
            from: 1,
            to: Some(3),
            limit: None,
        },
        direction: ReadDirection::Backward,
        ..ReadStreamParams::default()
    };
    assert_eq!(
        batches(backward(
            transcript(5).into_bytes(),
            ranged,
            ReadChunk::Single,
        )),
        vec![vec![3], vec![2], vec![1]],
    );
}

#[test]
fn backward_drops_a_trailing_partial_line() {
    let mut bytes = transcript(3).into_bytes();
    bytes.extend_from_slice(b"{\"type\":\"user\",\"uuid\":\"tail\"}");
    assert_eq!(
        batches(backward(
            bytes,
            ReadStreamParams::default(),
            ReadChunk::Batch(8),
        )),
        vec![vec![2, 1, 0]],
    );
}

/// 旧文件没有行内修订号：反向先统计条数，再从末尾按总数递减编号。
#[test]
fn backward_numbers_legacy_lines_without_inline_revision() {
    let legacy: String = (0..3)
        .map(|revision| {
            let format = if revision == 0 { "\"format\":2," } else { "" };
            format!(
                "{{{format}\"type\":\"user\",\"uuid\":\"u-{revision}\",\"message\":{{\"role\":\"user\",\"content\":\"x\"}}}}\n"
            )
        })
        .collect();
    assert_eq!(
        batches(backward(
            legacy.into_bytes(),
            ReadStreamParams::default(),
            ReadChunk::Single,
        )),
        vec![vec![2], vec![1], vec![0]],
    );
}

/// 分支基线指针不带行内修订号，位于文件首行：反向读取时修订号按 0 给出。
#[test]
fn backward_gives_the_branch_pointer_revision_zero() {
    let mut bytes = String::from(
        "{\"type\":\"branch\",\"parentSessionId\":\"p\",\"parentRevision\":1,\"format\":2}\n",
    );
    for revision in 0..2 {
        bytes.push_str(&entry_line(revision, None, "user"));
    }
    assert_eq!(
        batches(backward(
            bytes.into_bytes(),
            ReadStreamParams::default(),
            ReadChunk::Single,
        )),
        // 分支指针首行没有行内修订号，按 0 编号，因此最后一个 0 是指针本身。
        vec![vec![1], vec![0], vec![0]],
    );
}

// ---- 超过读缓冲的单行 ----

#[test]
fn forward_reads_a_line_larger_than_the_read_buffer() {
    let payload = READ_BUFFER_BYTES + 64 * 1024;
    let mut bytes = entry_line(0, Some(2), "user");
    bytes.push_str(&large_entry_line(1, None, payload, "assistant"));
    bytes.push_str(&entry_line(2, None, "user"));

    let items = records(forward(
        bytes.as_bytes(),
        ReadStreamParams::default(),
        ReadChunk::Single,
    ));
    assert_eq!(items.len(), 3);
    assert_eq!(items[1][0].revision, 1);
    assert_eq!(
        items[1][0].entry["message"]["content"]
            .as_str()
            .unwrap()
            .len(),
        payload,
        "超过读缓冲的单行必须完整读出",
    );
    assert_eq!(items[2][0].revision, 2);

    // 字节封顶时单条超过上限仍单独成项（至少一条）。
    let by_bytes = records(forward(
        bytes.as_bytes(),
        ReadStreamParams::default(),
        ReadChunk::Bytes(1),
    ));
    assert_eq!(
        by_bytes
            .iter()
            .map(|batch| batch
                .iter()
                .map(|record| record.revision)
                .collect::<Vec<_>>())
            .collect::<Vec<_>>(),
        vec![vec![0], vec![1], vec![2]],
    );

    // limit 在超大行之后仍然停止。
    let limited = ReadStreamParams {
        limit: Some(2),
        ..ReadStreamParams::default()
    };
    let items = records(forward(bytes.as_bytes(), limited, ReadChunk::Single));
    assert_eq!(items.len(), 2);
    assert_eq!(items[1][0].revision, 1);
}

#[test]
fn backward_reads_a_line_larger_than_the_read_buffer() {
    let payload = READ_BUFFER_BYTES + 64 * 1024;
    let mut bytes = entry_line(0, Some(2), "user");
    bytes.push_str(&large_entry_line(1, None, payload, "assistant"));
    bytes.push_str(&entry_line(2, None, "user"));

    let items = records(backward(
        bytes.clone().into_bytes(),
        ReadStreamParams::default(),
        ReadChunk::Single,
    ));
    assert_eq!(items.len(), 3);
    assert_eq!(items[0][0].revision, 2);
    assert_eq!(items[1][0].revision, 1);
    assert_eq!(
        items[1][0].entry["message"]["content"]
            .as_str()
            .unwrap()
            .len(),
        payload,
        "反向跨块拼接的超长行必须完整",
    );
    assert_eq!(items[2][0].revision, 0);
    assert_eq!(
        batches(backward(
            bytes.into_bytes(),
            ReadStreamParams::default(),
            ReadChunk::Single,
        )),
        vec![vec![2], vec![1], vec![0]],
    );
}

#[test]
fn both_directions_read_large_first_and_last_lines() {
    let payload = READ_BUFFER_BYTES + 64 * 1024;
    let mut bytes = large_entry_line(0, Some(2), payload, "user");
    bytes.push_str(&entry_line(1, None, "user"));
    bytes.push_str(&large_entry_line(2, None, payload, "assistant"));

    let forward_items = records(forward(
        bytes.as_bytes(),
        ReadStreamParams::default(),
        ReadChunk::Batch(8),
    ));
    assert_eq!(forward_items.len(), 1);
    let forward_records = &forward_items[0];
    assert_eq!(forward_records.len(), 3);
    assert_eq!(
        forward_records[0].entry["message"]["content"]
            .as_str()
            .unwrap()
            .len(),
        payload
    );
    assert_eq!(
        forward_records[2].entry["message"]["content"]
            .as_str()
            .unwrap()
            .len(),
        payload
    );

    let backward_items = records(backward(
        bytes.into_bytes(),
        ReadStreamParams {
            direction: ReadDirection::Backward,
            ..ReadStreamParams::default()
        },
        ReadChunk::Batch(8),
    ));
    assert_eq!(backward_items.len(), 1);
    let backward_records = &backward_items[0];
    assert_eq!(backward_records.len(), 3);
    assert_eq!(backward_records[0].revision, 2);
    assert_eq!(
        backward_records[0].entry["message"]["content"]
            .as_str()
            .unwrap()
            .len(),
        payload
    );
    assert_eq!(
        backward_records[2].entry["message"]["content"]
            .as_str()
            .unwrap()
            .len(),
        payload
    );
}

#[test]
fn partial_tail_larger_than_a_block_is_dropped_in_both_directions() {
    let payload = READ_BUFFER_BYTES + 64 * 1024;
    let mut bytes = transcript(2);
    // 末尾半行没有换行，且长度超过一个读块。
    let partial = large_entry_line(9, None, payload, "user");
    bytes.push_str(partial.strip_suffix('\n').unwrap());

    assert_eq!(
        batches(forward(
            bytes.as_bytes(),
            ReadStreamParams::default(),
            ReadChunk::Batch(8),
        )),
        vec![vec![0, 1]],
    );
    assert_eq!(
        batches(backward(
            bytes.into_bytes(),
            ReadStreamParams {
                direction: ReadDirection::Backward,
                ..ReadStreamParams::default()
            },
            ReadChunk::Batch(8),
        )),
        vec![vec![1, 0]],
    );
}

// ---- 行内顶层预判 / 提前剔除 ----

#[test]
fn select_prefilter_decides_without_parsing_json() {
    let selected = plan(
        ReadStreamParams {
            select: Some(vec![EntryType::Summary]),
            ..ReadStreamParams::default()
        },
        ReadChunk::Single,
    );
    let modern_user = br#"{"type":"user","uuid":"u","revision":1}"#;
    let modern_summary = br#"{"type":"summary","uuid":"s","revision":2}"#;
    assert!(selected.skips_before_parsing(modern_user, false));
    assert!(!selected.skips_before_parsing(modern_summary, false));
    // 现代文件确认后只看行首的 type/subtype，同样得到正确结论。
    assert!(selected.skips_before_parsing(modern_user, true));
    assert!(!selected.skips_before_parsing(modern_summary, true));
    assert!(selected.skips_before_parsing(
        br#"{"type":"attachment","subtype":"metadata-change/cwd","revision":1,"name":"cwd"}"#,
        true
    ));
    assert!(
        selected.skips_before_parsing(br#"{"type":"system","subtype":"init","revision":0}"#, true)
    );
    assert!(selected.skips_before_parsing(
        br#"{"type":"user","message":{"type":"summary"},"revision":1}"#,
        true
    ));

    // 旧格式没有行内修订号：修订号按条数编号，不能跳过。
    assert!(!selected.skips_before_parsing(br#"{"type":"user","uuid":"u"}"#, false));
    // 分支指针没有行内修订号，交给完整解析（分支判定不能丢）。
    assert!(!selected.skips_before_parsing(
        br#"{"type":"branch","parentSessionId":"p","parentRevision":1,"format":2}"#,
        false,
    ));
    // 键值含转义、重复键等无法可靠判别的情况交给完整解析。
    assert!(!selected.skips_before_parsing(br#"{"\u0074ype":"user","revision":1}"#, false,));
    assert!(
        !selected.skips_before_parsing(br#"{"type":"user","type":"summary","revision":1}"#, false)
    );
    assert!(!selected.skips_before_parsing(b"not json", false));
    assert!(!selected.skips_before_parsing(b"not json", true));
    // 只看顶层 type：嵌套 message.type 不影响。
    assert!(selected.skips_before_parsing(
        br#"{"type":"user","message":{"type":"summary"},"revision":1}"#,
        false,
    ));
    assert!(selected.skips_before_parsing(
        br#"{"type":"user","message":{"type":"summary"},"revision":1}"#,
        true,
    ));
    // 按 subtype 判别的 system 条目同样预判准确。
    assert!(
        selected
            .skips_before_parsing(br#"{"type":"system","subtype":"init","revision":0}"#, false,)
    );

    // 没开 select / 跳过快照时从不预判。
    let plain = plan(ReadStreamParams::default(), ReadChunk::Single);
    assert!(!plain.skips_before_parsing(modern_user, false));
    assert!(!plain.skips_before_parsing(modern_user, true));

    // 跳过快照也会提前剔除。
    let skip = plan(
        ReadStreamParams {
            skip_file_history_snapshots: true,
            ..ReadStreamParams::default()
        },
        ReadChunk::Single,
    );
    assert!(skip.skips_before_parsing(br#"{"type":"file-history-snapshot","revision":3}"#, false,));
    assert!(skip.skips_before_parsing(br#"{"type":"file-history-snapshot","revision":3}"#, true,));
    assert!(!skip.skips_before_parsing(modern_user, false));
}

#[test]
fn select_and_snapshot_filters_work_in_both_directions() {
    let mut modern = entry_line(0, Some(2), "user");
    modern.push_str(&summary_line(1, None));
    modern.push_str(&entry_line(2, None, "user"));
    modern.push_str(&snapshot_line(3));
    modern.push_str(&summary_line(4, None));

    let selected = ReadStreamParams {
        select: Some(vec![EntryType::Summary]),
        ..ReadStreamParams::default()
    };
    assert_eq!(
        batches(forward(
            modern.as_bytes(),
            selected.clone(),
            ReadChunk::Batch(2),
        )),
        vec![vec![1, 4]],
    );
    assert_eq!(
        batches(backward(
            modern.clone().into_bytes(),
            ReadStreamParams {
                direction: ReadDirection::Backward,
                ..selected.clone()
            },
            ReadChunk::Single,
        )),
        vec![vec![4], vec![1]],
    );

    let skipping = ReadStreamParams {
        skip_file_history_snapshots: true,
        ..ReadStreamParams::default()
    };
    assert_eq!(
        batches(forward(
            modern.as_bytes(),
            skipping.clone(),
            ReadChunk::Single,
        )),
        vec![vec![0], vec![1], vec![2], vec![4]],
    );
    assert_eq!(
        batches(backward(
            modern.into_bytes(),
            ReadStreamParams {
                direction: ReadDirection::Backward,
                ..skipping
            },
            ReadChunk::Single,
        )),
        vec![vec![4], vec![2], vec![1], vec![0]],
    );

    // 旧格式（无行内修订号）：预判不生效，过滤与编号仍基于完整解析。
    let legacy: String = [
        r#"{"format":2,"type":"user","uuid":"u-0","message":{"role":"user","content":"x"}}"#,
        r#"{"type":"summary","uuid":"s-1"}"#,
        r#"{"type":"user","uuid":"u-2","message":{"role":"user","content":"x"}}"#,
        r#"{"type":"summary","uuid":"s-3"}"#,
    ]
    .iter()
    .map(|line| format!("{line}\n"))
    .collect();
    assert_eq!(
        batches(forward(
            legacy.as_bytes(),
            selected.clone(),
            ReadChunk::Batch(2),
        )),
        vec![vec![1, 3]],
    );
    assert_eq!(
        batches(backward(
            legacy.into_bytes(),
            ReadStreamParams {
                direction: ReadDirection::Backward,
                ..selected
            },
            ReadChunk::Single,
        )),
        vec![vec![3], vec![1]],
    );
}

#[test]
fn parallel_forward_matches_sequential_for_large_modern_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("large.jsonl");
    let mut content = String::new();
    // 首行带 format 与行内修订号（走并行路径），后面混入无行内修订号的行验证消费端顺序补号。
    for revision in 0..15000_u64 {
        if revision == 0 {
            content.push_str(&entry_line(revision, Some(2), "user"));
        } else if revision % 1000 == 7 {
            let value = serde_json::json!({
                "type": "user",
                "uuid": format!("u-{revision}"),
                "message": { "role": "user", "content": "legacy-like" },
            });
            content.push_str(&format!("{value}\n"));
        } else {
            content.push_str(&entry_line(revision, None, "user"));
        }
    }
    assert!(
        content.len() > 1024 * 1024,
        "fixture must cross the parallel threshold"
    );
    std::fs::write(&path, content.as_bytes()).unwrap();

    let params = ReadStreamParams::default();
    let chunk = ReadChunk::Batch(256);
    let sequential: Vec<EntryRecord> = forward(content.as_bytes(), params.clone(), chunk)
        .flat_map(|batch| batch.unwrap())
        .collect();
    assert!(crate::codeagent::transcript_jsonl::stream_parallel::eligible(&path, &params, chunk));
    let parallel = crate::codeagent::transcript_jsonl::stream_parallel::ParallelForward::new(
        path,
        session(),
        chunk,
    )
    .unwrap();
    let parallel: Vec<EntryRecord> = parallel.flat_map(|batch| batch.unwrap()).collect();
    let normalize = |records: Vec<EntryRecord>| {
        records
            .into_iter()
            .map(|record| (record.revision, record.entry.to_string()))
            .collect::<Vec<_>>()
    };
    assert_eq!(normalize(parallel), normalize(sequential));
}
