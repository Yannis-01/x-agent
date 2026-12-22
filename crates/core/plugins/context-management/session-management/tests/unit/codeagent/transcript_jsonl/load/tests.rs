use super::*;
use serde_json::json;
use std::fs;
use std::io::{self, Write};

/// 一条合法的 `user` 行（以 `\n` 结尾），`uuid` 为 `u-{n}`。
fn user_line(n: usize) -> Vec<u8> {
    let mut line = serde_json::to_vec(&json!({
        "type": "user",
        "uuid": format!("u-{n}"),
        "message": {"content": format!("msg {n}")},
    }))
    .unwrap();
    line.push(b'\n');
    line
}

/// 生成一个超过 [`STREAMING_THRESHOLD_BYTES`] 的 JSONL：`good` 条合法 user 行（每行约
/// 960 字节，与 [`READ_CHUNK_BYTES`] 不成整数倍，行会跨块边界），正中间夹一条坏行和一个
/// 空行，末尾是一条没有换行的半行。返回（字节，合法行数）。
fn big_jsonl(good: usize) -> (Vec<u8>, usize) {
    let mut bytes = Vec::new();
    for n in 0..good {
        if n == good / 2 {
            bytes.extend_from_slice(b"{broken json\n\n");
        }
        bytes.extend_from_slice(
            format!(
                "{{\"type\":\"user\",\"uuid\":\"u-{n}\",\"message\":{{\"content\":\"{}\"}}}}\n",
                "x".repeat(900)
            )
            .as_bytes(),
        );
    }
    bytes.extend_from_slice(b"{\"type\":\"user\",\"uuid\":\"half");
    (bytes, good)
}

fn revisions(records: &[EntryRecord]) -> Vec<Revision> {
    records.iter().map(|record| record.revision).collect()
}

fn uuids(records: &[EntryRecord]) -> Vec<&str> {
    records
        .iter()
        .map(|record| record.entry["uuid"].as_str().unwrap())
        .collect()
}

/// `EntryRecord` 没有 `PartialEq`，逐字段比较。
fn assert_records_equal(actual: &[EntryRecord], expected: &[EntryRecord]) {
    assert_eq!(actual.len(), expected.len(), "record counts differ");
    for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(actual.revision, expected.revision, "record {index}");
        assert_eq!(actual.entry, expected.entry, "record {index}");
        assert_eq!(actual.operation_id, expected.operation_id, "record {index}");
        assert_eq!(actual.created_at, expected.created_at, "record {index}");
    }
}

/// 以追加模式向 `file` 写入更多行（模拟外部进程 / 写队列的追加）。
fn append(file: &Path, bytes: &[u8]) {
    fs::OpenOptions::new()
        .append(true)
        .open(file)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

/// 最小的 tracing subscriber：同时捕获正文与属性，避免只检查正文而漏掉结构化字段。
#[derive(Default)]
struct EventCapture {
    events: Mutex<Vec<(tracing::Level, String)>>,
    fields: Mutex<Vec<(String, String)>>,
}

impl tracing::subscriber::Subscriber for EventCapture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut message = String::new();
        // message 字段以 `fmt::Arguments` 记录，经 `record_debug` 到达这里。
        event.record(
            &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                let value = format!("{value:?}").trim_matches('"').to_owned();
                if field.name() == "message" {
                    message = value;
                } else {
                    self.fields
                        .lock()
                        .unwrap()
                        .push((field.name().to_owned(), value));
                }
            },
        );
        self.events
            .lock()
            .unwrap()
            .push((*event.metadata().level(), message));
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

#[test]
fn constants_match_the_design_values() {
    assert_eq!(STREAMING_THRESHOLD_BYTES, 5 * 1024 * 1024);
    assert_eq!(READ_CHUNK_BYTES, 1024 * 1024);
    assert_eq!(CACHE_TTL, Duration::from_secs(30));
    assert_eq!(CACHE_CAPACITY, 50);
}

#[test]
fn load_future_is_send_and_cache_is_shareable() {
    fn assert_send_sync<T: Send + Sync>(_: &T) {}
    fn assert_send<T: Send>(_: &T) {}
    let cache = LoadCache::default();
    assert_send_sync(&cache);
    let path = PathBuf::new();
    assert_send(&cache.load(&path));
}

#[test]
fn loaded_transcript_empty_is_a_fresh_instance_with_revision_zero() {
    let first = LoadedTranscript::empty();
    let second = LoadedTranscript::empty();
    assert!(!Arc::ptr_eq(&first, &second));
    assert!(first.records.is_empty());
    assert_eq!(first.revision(), 0);
}

#[tokio::test]
async fn load_parses_records_with_sequential_revisions() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.v2.jsonl");
    fs::write(&file, [user_line(0), user_line(1), user_line(2)].concat()).unwrap();
    let cache = LoadCache::default();

    let loaded = cache.load(&file).await;

    assert_eq!(loaded.records.len(), 3);
    assert_eq!(loaded.revision(), 3);
    assert_eq!(revisions(&loaded.records), [0, 1, 2]);
    assert_eq!(uuids(&loaded.records), ["u-0", "u-1", "u-2"]);
    assert!(
        loaded
            .records
            .iter()
            .all(|record| record.operation_id.is_none())
    );
    assert_eq!(cache.len(), 1);
}

#[tokio::test]
async fn load_drops_trailing_partial_line_and_skips_bad_lines() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.v2.jsonl");
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&user_line(0));
    bytes.extend_from_slice(b"{broken json\n");
    bytes.extend_from_slice(&user_line(1));
    // 没有换行结尾的半行：即使它本身是合法 JSON 也不算完整行。
    bytes.extend_from_slice(br#"{"type":"user","uuid":"u-2"}"#);
    fs::write(&file, &bytes).unwrap();
    let cache = LoadCache::default();

    let loaded = cache.load(&file).await;

    assert_eq!(loaded.records.len(), 2);
    assert_eq!(loaded.revision(), 2);
    // 坏行被跳过且不占修订号。
    assert_eq!(revisions(&loaded.records), [0, 1]);
    assert_eq!(uuids(&loaded.records), ["u-0", "u-1"]);
}

#[tokio::test]
async fn load_missing_file_returns_empty_not_error() {
    let dir = tempfile::tempdir().unwrap();
    let cache = LoadCache::default();

    let loaded = cache.load(&dir.path().join("missing.v2.jsonl")).await;

    assert!(loaded.records.is_empty());
    assert_eq!(loaded.revision(), 0);
    // 文件不存在 → 空结果，且不缓存。
    assert_eq!(cache.len(), 0);

    // 父路径是普通文件时 stat 同样失败（NotFound），也是空结果。
    let blocker = dir.path().join("blocker");
    fs::write(&blocker, b"file").unwrap();
    let loaded = cache.load(&blocker.join("child.v2.jsonl")).await;
    assert!(loaded.records.is_empty());
    assert_eq!(cache.len(), 0);
}

#[test]
fn missing_file_is_a_debug_event_while_other_stat_failures_warn() {
    // 文件不存在是正常情形（未知会话 / 尚未创建的子代理文件），不能刷 warn；其他 stat 失败才是故障。
    // 注册 dispatcher 时 tracing-core 会把全局最大级别提到 TRACE（默认 OFF），无需手动放开。
    let capture = Arc::new(EventCapture::default());
    tracing::subscriber::with_default(Arc::clone(&capture), || {
        log_stat_failure(&io::Error::new(ErrorKind::NotFound, "not found"));
        log_stat_failure(&io::Error::new(ErrorKind::PermissionDenied, "denied"));
    });

    let events = capture.events.lock().unwrap().clone();
    assert_eq!(
        events.iter().map(|(level, _)| *level).collect::<Vec<_>>(),
        [tracing::Level::DEBUG, tracing::Level::WARN]
    );
    assert_eq!(
        events
            .iter()
            .map(|(_, message)| message.as_str())
            .collect::<Vec<_>>(),
        [
            "transcript file not found; returning empty transcript",
            "transcript stat failed; returning empty transcript",
        ]
    );
}

#[test]
fn transcript_diagnostics_keep_categories_and_sizes_but_not_private_data() {
    use crate::codeagent::transcript_jsonl::layout::validate_agent_id;
    use context_management_contracts::transcript::transcript::TranscriptError;

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("private-path.v2.jsonl");
    fs::write(&file, b"private-prompt\nprivate-tail").unwrap();
    let capture = Arc::new(EventCapture::default());
    tracing::subscriber::with_default(Arc::clone(&capture), || {
        log_stat_failure(&io::Error::new(
            ErrorKind::PermissionDenied,
            "private-error",
        ));
        assert!(read_whole(&file).is_empty());
        assert!(read_streaming(&file).is_empty());
        let Err(TranscriptError::BackendError { reason, .. }) = validate_agent_id("/private-agent")
        else {
            panic!("invalid agent id should still fail");
        };
        assert!(reason.contains("/private-agent"));
    });
    let events = capture.events.lock().unwrap();
    let fields = capture.fields.lock().unwrap();
    assert!(!format!("{events:?} {fields:?}").contains("private-"));
    for (key, value) in [
        ("error.type", "permission_denied"),
        ("error.type", "invalid_agent_id"),
        ("line", "1"),
        ("bytes", "14"),
    ] {
        assert!(
            fields.iter().any(|(k, v)| k == key && v == value),
            "missing {key}={value}"
        );
    }
}

#[tokio::test]
async fn load_empty_file_returns_zero_records() {
    let dir = tempfile::tempdir().unwrap();
    let cache = LoadCache::default();

    let empty = dir.path().join("empty.v2.jsonl");
    fs::write(&empty, b"").unwrap();
    let loaded = cache.load(&empty).await;
    assert!(loaded.records.is_empty());
    assert_eq!(loaded.revision(), 0);
    // 空结果不缓存。
    assert_eq!(cache.len(), 0);

    // 只有空行 / 坏行 / 半行的文件同样是 0 条，也不缓存。
    let junk = dir.path().join("junk.v2.jsonl");
    fs::write(&junk, b"\n{broken\n   \n{\"type\":\"nope\"}\n{\"half").unwrap();
    let loaded = cache.load(&junk).await;
    assert!(loaded.records.is_empty());
    assert_eq!(loaded.revision(), 0);
    assert_eq!(cache.len(), 0);
}

#[tokio::test]
async fn load_on_a_directory_returns_empty_and_is_not_cached() {
    let dir = tempfile::tempdir().unwrap();
    let cache = LoadCache::default();

    // stat 成功但读取失败（目录不可当文件读）→ warn + 空结果，不缓存。
    let loaded = cache.load(dir.path()).await;

    assert!(loaded.records.is_empty());
    assert_eq!(loaded.revision(), 0);
    assert_eq!(cache.len(), 0);
}

#[tokio::test]
async fn load_skips_blank_unknown_and_non_object_lines_and_strips_crlf() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.v2.jsonl");
    let mut crlf = user_line(1);
    crlf.pop();
    crlf.extend_from_slice(b"\r\n");
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&user_line(0));
    bytes.extend_from_slice(b"\n"); // 空行
    bytes.extend_from_slice(b"{\"type\":\"nope\"}\n"); // 类别未知
    bytes.extend_from_slice(b"[1,2]\n"); // 非对象
    bytes.extend_from_slice(&crlf); // CRLF 行尾
    fs::write(&file, &bytes).unwrap();
    let cache = LoadCache::default();

    let loaded = cache.load(&file).await;

    assert_eq!(uuids(&loaded.records), ["u-0", "u-1"]);
    assert_eq!(revisions(&loaded.records), [0, 1]);
    // `\r` 已被剥离：CRLF 行解析出的条目与普通行一致。
    assert_eq!(loaded.records[1].entry["message"]["content"], "msg 1");
}

#[tokio::test]
async fn cache_hit_returns_same_instance_within_ttl() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.v2.jsonl");
    fs::write(&file, user_line(0)).unwrap();
    let cache = LoadCache::default();

    let first = cache.load(&file).await;
    let second = cache.load(&file).await;

    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(cache.len(), 1);
}

#[test]
fn cache_hit_requires_same_mtime_and_size_within_ttl() {
    // 端到端测试里追加一行会同时改变 mtime，无法单独证明 size 参与判定；
    // 这里直接写入缓存条目，逐项验证命中条件。
    let cache = LoadCache::default();
    let path = PathBuf::from("session.v2.jsonl");
    let now = Instant::now();
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_millis(1_700_000_000_000);
    let t1 = t0 + Duration::from_secs(1);
    let insert = |cache: &LoadCache, mtime: Option<SystemTime>, loaded_at: Instant| {
        cache.entries.lock().unwrap().insert(
            path.clone(),
            CacheEntry {
                mtime,
                size: 10,
                loaded_at,
                result: LoadedTranscript::empty(),
            },
        );
    };

    // 命中：mtime 与 size 均相同且在 TTL 内。
    insert(&cache, Some(t0), now);
    assert!(
        cache
            .lookup(
                &path,
                Stat {
                    mtime: Some(t0),
                    size: 10
                }
            )
            .is_some()
    );
    // 只有 size 变化 → 未命中：同一 mtime 粒度内的追加靠 size 判新鲜度。
    assert!(
        cache
            .lookup(
                &path,
                Stat {
                    mtime: Some(t0),
                    size: 11
                }
            )
            .is_none()
    );
    // 只有 mtime 变化 → 未命中。
    assert!(
        cache
            .lookup(
                &path,
                Stat {
                    mtime: Some(t1),
                    size: 10
                }
            )
            .is_none()
    );
    // 不同路径 → 未命中。
    assert!(
        cache
            .lookup(
                Path::new("other.v2.jsonl"),
                Stat {
                    mtime: Some(t0),
                    size: 10
                }
            )
            .is_none()
    );

    // TTL 边界：loaded_at 距今已达 CACHE_TTL 即过期。
    insert(&cache, Some(t0), now - CACHE_TTL);
    assert!(
        cache
            .lookup(
                &path,
                Stat {
                    mtime: Some(t0),
                    size: 10
                }
            )
            .is_none()
    );

    // 平台不提供 mtime（None）：双方都为 None 视为相等，只看 size 与 TTL。
    insert(&cache, None, now);
    assert!(
        cache
            .lookup(
                &path,
                Stat {
                    mtime: None,
                    size: 10
                }
            )
            .is_some()
    );
    assert!(
        cache
            .lookup(
                &path,
                Stat {
                    mtime: None,
                    size: 11
                }
            )
            .is_none()
    );
    assert!(
        cache
            .lookup(
                &path,
                Stat {
                    mtime: Some(t0),
                    size: 10
                }
            )
            .is_none()
    );
}

#[tokio::test]
async fn cache_reloads_when_file_size_changes() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.v2.jsonl");
    fs::write(&file, user_line(0)).unwrap();
    let cache = LoadCache::default();
    let first = cache.load(&file).await;

    // 外部追加一行：size 变化使缓存失效（不依赖 mtime 精度）。
    append(&file, &user_line(1));
    let second = cache.load(&file).await;

    assert!(!Arc::ptr_eq(&first, &second));
    assert_eq!(second.records.len(), first.records.len() + 1);
    assert_eq!(second.revision(), 2);
    assert_eq!(uuids(&second.records), ["u-0", "u-1"]);
    // 同一路径原地替换，不新增条目；新结果随即被缓存。
    assert_eq!(cache.len(), 1);
    assert!(Arc::ptr_eq(&second, &cache.load(&file).await));
}

#[tokio::test]
async fn invalidate_forces_reload() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.v2.jsonl");
    fs::write(&file, [user_line(0), user_line(1)].concat()).unwrap();
    let cache = LoadCache::default();
    let first = cache.load(&file).await;

    cache.invalidate(&file);

    assert_eq!(cache.len(), 0);
    let second = cache.load(&file).await;
    assert!(!Arc::ptr_eq(&first, &second));
    assert_records_equal(&second.records, &first.records);
    assert_eq!(cache.len(), 1);

    // 对未缓存的路径 invalidate 是空操作。
    cache.invalidate(&dir.path().join("other.v2.jsonl"));
    assert_eq!(cache.len(), 1);
}

#[tokio::test]
async fn concurrent_loads_share_one_result() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.v2.jsonl");
    fs::write(&file, [user_line(0), user_line(1)].concat()).unwrap();
    let cache = Arc::new(LoadCache::default());

    let mut spawns = Vec::new();
    for _ in 0..10 {
        let cache = Arc::clone(&cache);
        let path = file.clone();
        spawns.push(tokio::spawn(async move { cache.load(&path).await }));
    }
    let mut results = Vec::new();
    for spawned in spawns {
        results.push(spawned.await.unwrap());
    }

    for pair in results.windows(2) {
        assert!(Arc::ptr_eq(&pair[0], &pair[1]));
    }
    assert_eq!(results[0].records.len(), 2);
    assert_eq!(cache.len(), 1);
}

/// 取消进行中的加载：inflight 登记随 future 的 Drop 立即移除（"settle 即删"对取消同样成立），
/// 同一路径随后的加载照常完成并缓存。
///
/// 发起方加载一个大文件，让"已登记、未完成"的窗口横跨一次长解析（阻塞线程上；本机 50k 行
/// 约 130 ms），远长于任何一次调度往返。发起方的推进由阻塞线程池的完成回调驱动，与本任务的
/// 让出无关：不能用"让出若干次"去等一个微秒级的窗口，CPU 紧张时整个窗口会在一次让出内溜走。
#[tokio::test]
async fn cancelling_an_inflight_load_clears_its_registration() {
    const LINES: usize = 50_000;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.v2.jsonl");
    let mut bytes = Vec::new();
    for n in 0..LINES {
        bytes.extend_from_slice(&user_line(n));
    }
    fs::write(&file, &bytes).unwrap();
    let cache = Arc::new(LoadCache::default());

    let initiator_cache = Arc::clone(&cache);
    let path = file.clone();
    let initiator = tokio::spawn(async move { initiator_cache.load(&path).await });
    // 让出直到发起方完成首次 stat 并登记 inflight；有上限，不会无限自旋。登记之后解析还要
    // 跑上百毫秒，本任务下一次被轮询时窗口必然仍然开着。
    let deadline = Instant::now() + Duration::from_secs(5);
    while cache.inflight.lock().unwrap().is_empty() {
        assert!(
            Instant::now() < deadline,
            "inflight registration was never observed within 5 s (cached entries: {})",
            cache.len()
        );
        tokio::task::yield_now().await;
    }
    assert_eq!(cache.inflight.lock().unwrap().len(), 1);
    assert_eq!(cache.len(), 0, "加载尚未完成，不应有缓存条目");

    initiator.abort();
    assert!(initiator.await.unwrap_err().is_cancelled());
    // "settle 即删"对取消同样成立：被取消的加载不会把登记留在表里。
    assert!(cache.inflight.lock().unwrap().is_empty());
    assert_eq!(cache.len(), 0);

    // 之后的加载照常完成并缓存，登记表保持干净。
    let loaded = cache.load(&file).await;
    assert_eq!(loaded.records.len(), LINES);
    assert_eq!(loaded.revision(), LINES as Revision);
    assert_eq!(cache.len(), 1);
    assert!(cache.inflight.lock().unwrap().is_empty());
}

#[tokio::test]
async fn cache_capacity_overflow_clears_all() {
    let dir = tempfile::tempdir().unwrap();
    let cache = LoadCache::default();
    // 51 个不同的非空文件：前 50 个正好填满容量，第 51 个触发全清。
    let files: Vec<PathBuf> = (0..=CACHE_CAPACITY)
        .map(|n| dir.path().join(format!("s{n:02}.v2.jsonl")))
        .collect();
    let mut firsts = Vec::new();
    for (n, file) in files.iter().enumerate() {
        fs::write(file, user_line(n)).unwrap();
        firsts.push(cache.load(file).await);
        if n < CACHE_CAPACITY {
            assert_eq!(cache.len(), n + 1);
        }
    }

    assert_eq!(cache.len(), 1);
    // 只剩最后一个；之前 50 个全部被清掉（不是 LRU 淘汰一个）。
    let last = CACHE_CAPACITY;
    assert!(Arc::ptr_eq(&cache.load(&files[last]).await, &firsts[last]));
    assert!(!Arc::ptr_eq(&cache.load(&files[0]).await, &firsts[0]));
    assert_eq!(cache.len(), 2);
}

#[tokio::test]
async fn load_uncached_only_caches_when_the_file_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.v2.jsonl");
    fs::write(&file, user_line(0)).unwrap();
    let cache = LoadCache::default();
    let before = stat(&file).await.unwrap();

    // 加载前 stat 与加载后不一致（模拟加载期间文件变化）→ 结果返回但不缓存。
    let changed = Stat {
        size: before.size - 1,
        ..before
    };
    let uncached = cache.load_uncached(&file, changed).await;
    assert_eq!(uncached.records.len(), 1);
    assert_eq!(cache.len(), 0);

    // 前后一致 → 以该 stat 写入缓存，随后的 load 直接命中。
    let stored = cache.load_uncached(&file, before).await;
    assert_eq!(cache.len(), 1);
    assert!(Arc::ptr_eq(&stored, &cache.load(&file).await));
}

#[test]
fn parse_complete_lines_consumes_only_newline_terminated_lines() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&user_line(0));
    bytes.extend_from_slice(b"{broken\n");
    bytes.extend_from_slice(&user_line(1));
    bytes.extend_from_slice(br#"{"type":"user""#);

    let mut records = Vec::new();
    let mut line_no = 1;
    let consumed = parse_complete_lines(&bytes, &mut records, &mut line_no);

    assert_eq!(consumed, bytes.len() - br#"{"type":"user""#.len());
    assert_eq!(uuids(&records), ["u-0", "u-1"]);
    assert_eq!(revisions(&records), [0, 1]);
    // 行号按物理行推进（坏行也占一个行号），半行尚未计数。
    assert_eq!(line_no, 4);

    // 没有 `\n` 的输入：什么都不消费、不解析、不推进行号。
    let mut records = Vec::new();
    let mut line_no = 7;
    assert_eq!(
        parse_complete_lines(b"{partial", &mut records, &mut line_no),
        0
    );
    assert_eq!(parse_complete_lines(b"", &mut records, &mut line_no), 0);
    assert!(records.is_empty());
    assert_eq!(line_no, 7);
}

#[test]
fn whole_read_and_streaming_read_agree_on_edge_cases() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.v2.jsonl");
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&user_line(0));
    bytes.extend_from_slice(b"\n"); // 空行
    bytes.extend_from_slice(b"{broken\n"); // 坏行
    bytes.extend_from_slice(&user_line(1));
    bytes.extend_from_slice(b"[1,2]\n"); // 非对象
    bytes.extend_from_slice(br#"{"type":"user","uuid":"half"#); // 末尾半行
    fs::write(&file, &bytes).unwrap();

    let via_whole = read_whole(&file);
    let via_streaming = read_streaming(&file);

    assert_records_equal(&via_streaming, &via_whole);
    assert_eq!(uuids(&via_streaming), ["u-0", "u-1"]);
}

#[test]
fn read_errors_yield_no_records() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.v2.jsonl");
    assert!(read_whole(&missing).is_empty());
    assert!(read_streaming(&missing).is_empty());
    // 目录可 stat 不可读：两条路径都返回空。
    assert!(read_whole(dir.path()).is_empty());
    assert!(read_streaming(dir.path()).is_empty());
    let loaded = load_from_disk(dir.path());
    assert!(loaded.records.is_empty());
}

#[tokio::test]
async fn streaming_path_matches_full_read_path() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("big.v2.jsonl");
    let (bytes, good) = big_jsonl(6000);
    assert!(bytes.len() as u64 > STREAMING_THRESHOLD_BYTES);
    fs::write(&file, &bytes).unwrap();

    // 文件超过阈值：load_from_disk 走流式路径；两条路径产出完全一致。
    let via_whole = read_whole(&file);
    let via_streaming = read_streaming(&file);
    assert_records_equal(&via_streaming, &via_whole);
    let loaded = load_from_disk(&file);
    assert_records_equal(&loaded.records, &via_whole);

    // 记录数与逐行手算一致：坏行、空行不占号，修订号连续；末尾半行被丢弃。
    assert_eq!(loaded.records.len(), good);
    assert_eq!(loaded.revision(), good as Revision);
    assert_eq!(
        revisions(&loaded.records),
        (0..good as Revision).collect::<Vec<_>>()
    );
    assert_eq!(
        uuids(&loaded.records).last(),
        Some(&format!("u-{}", good - 1).as_str())
    );
    assert!(
        loaded
            .records
            .iter()
            .all(|record| record.entry["type"] == "user")
    );

    // 大文件同样经缓存共享。
    let cache = LoadCache::default();
    let first = cache.load(&file).await;
    let second = cache.load(&file).await;
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(first.revision(), good as Revision);
    assert_eq!(cache.len(), 1);
}

#[test]
fn persisted_revision_holes_are_not_renumbered_by_the_loader() {
    let records = vec![
        parse_record(br#"{"type":"user","uuid":"u-0","revision":0}"#, 0).expect("first record"),
        parse_record(br#"{"type":"user","uuid":"u-2","revision":2}"#, 1)
            .expect("record after the hole"),
    ];
    let loaded = LoadedTranscript {
        records,
        branch: None,
        read_failed: false,
        format: Some(2),
    };
    assert_eq!(revisions(&loaded.records), [0, 2]);
    assert_eq!(
        loaded.revision(),
        3,
        "the failed revision 1 must stay a hole"
    );
}

#[test]
fn load_distinguishes_read_failure_from_an_absent_file() {
    let dir = tempfile::tempdir().unwrap();
    let failed = load_from_disk(dir.path());
    assert!(
        failed.read_failed,
        "reading a directory must not be treated as an empty transcript"
    );
    assert!(failed.records.is_empty());

    let missing = dir.path().join("missing.v2.jsonl");
    let absent = load_from_disk(&missing);
    assert!(!absent.read_failed, "an absent file is a valid empty start");
    assert!(absent.records.is_empty());
}

#[test]
fn branch_pointer_does_not_occupy_a_revision_and_is_exposed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.v2.jsonl");
    let mut bytes = Vec::new();
    bytes.extend_from_slice(
        b"{\"type\":\"branch\",\"format\":2,\"parentSessionId\":\"parent\",\"parentRevision\":9}\n",
    );
    bytes.extend_from_slice(&user_line(0));
    fs::write(&path, &bytes).unwrap();

    let loaded = load_from_disk(&path);
    assert_eq!(loaded.format, Some(2));
    assert_eq!(
        loaded.branch(),
        Some(&BranchHead {
            parent_session_id: "parent".to_owned(),
            parent_revision: 9,
        })
    );
    assert_eq!(
        revisions(&loaded.records),
        [0, 0],
        "分支指针不占号，首条内容条目从 0 开始"
    );
    assert_eq!(
        loaded.revision(),
        1,
        "写入侧只按内容条目计数，基线边界由 branch 载荷单独承载"
    );
}

#[test]
fn self_contained_transcript_has_no_branch_head() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.v2.jsonl");
    let bytes =
        b"{\"type\":\"user\",\"format\":2,\"uuid\":\"u-0\",\"message\":{\"content\":\"msg 0\"}}\n"
            .to_vec();
    fs::write(&path, &bytes).unwrap();

    let loaded = load_from_disk(&path);
    assert_eq!(loaded.format, Some(2));
    assert!(loaded.branch().is_none());
    assert_eq!(loaded.revision(), 1);
}
