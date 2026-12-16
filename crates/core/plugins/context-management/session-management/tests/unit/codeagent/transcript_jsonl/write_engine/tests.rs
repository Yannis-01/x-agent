use super::*;
use std::fs;

/// 永不触发的刷写间隔：需要精确控制"是否已 drain"的测试用它关闭定时器路径。
const NEVER: Duration = Duration::from_secs(3600);

/// 删除栅栏的 reject 原因（独立字面量，不引用实现常量）。
const FENCED: &str = "delete fenced";

/// 12 字节、以 `\n` 结尾的一行：`line-00000\n`。
fn line(n: usize) -> Vec<u8> {
    format!("line-{n:05}\n").into_bytes()
}

fn expected_lines(range: std::ops::Range<usize>) -> Vec<String> {
    range.map(|n| format!("line-{n:05}")).collect()
}

fn lines_of(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// 等待回执；发送端被丢弃视为测试失败（而不是把它当成一种 reject）。
async fn receipt(rx: oneshot::Receiver<Result<(), String>>) -> Result<(), String> {
    rx.await.expect("receipt sender must not be dropped")
}

fn pending(line: &[u8]) -> Pending {
    let (receipt, _rx) = oneshot::channel();
    Pending {
        line: line.to_vec(),
        receipt,
        sync: false,
    }
}

/// `chunk_batch` 的返回类型：每块是（拼接后的字节，这块里各行回执的发送端）。
fn chunk_bytes(chunks: &[Chunk]) -> Vec<Vec<u8>> {
    chunks.iter().map(|chunk| chunk.bytes.clone()).collect()
}

fn chunk_sizes(chunks: &[Chunk]) -> Vec<usize> {
    chunks.iter().map(|chunk| chunk.receipts.len()).collect()
}

/// 轮询到 `path` 首次非空为止（10 ms 步长，上限 2 s），返回那一刻的行数；超时即 panic。
///
/// 文件不存在或刚创建还没有内容都算"未写出"。用于"不调用 flush、等定时器写出"的断言：
/// 不假设「定时器 + spawn_blocking 往返」在任何固定时间内完成。
async fn first_non_empty_line_count(path: &Path) -> usize {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let count = fs::read_to_string(path).map_or(0, |text| text.lines().count());
        if count > 0 {
            return count;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the timer drain did not land within 2 s ({})",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[test]
fn constants_match_the_design_values() {
    assert_eq!(FLUSH_INTERVAL, Duration::from_millis(100));
    assert_eq!(MAX_CHUNK_BYTES, 100 * 1024 * 1024);
}

#[test]
fn engine_is_shareable_and_its_async_methods_return_send_futures() {
    fn assert_send_sync<T: Send + Sync>(_: &T) {}
    fn assert_send<T: Send>(_: &T) {}
    let engine = WriteEngine::new(NEVER, MAX_CHUNK_BYTES);
    assert_send_sync(&engine);
    let file = PathBuf::new();
    assert_send(&engine.flush_path(&file));
    assert_send(&engine.flush_all());
    assert_send(&engine.wait_active_drain());
}

#[test]
fn chunk_batch_packs_consecutive_lines_up_to_the_limit() {
    // 每行 8 字节。
    let line = |n: usize| format!("{n:07}\n").into_bytes();
    let batch: VecDeque<Pending> = (0..5).map(|n| pending(&line(n))).collect();
    let chunks = chunk_batch(batch, 16);
    assert_eq!(chunk_sizes(&chunks), [2, 2, 1]);
    assert_eq!(
        chunk_bytes(&chunks),
        [
            [line(0), line(1)].concat(),
            [line(2), line(3)].concat(),
            line(4)
        ]
    );
}

#[test]
fn chunk_batch_keeps_an_oversized_line_whole_in_its_own_chunk() {
    // 6 字节、20 字节、6 字节、6 字节；上限 16。
    let short = |c: char| format!("{c}aaaa\n").into_bytes();
    let big = format!("{}\n", "x".repeat(19)).into_bytes();
    let lines = [short('a'), big, short('c'), short('d')];
    let batch: VecDeque<Pending> = lines.iter().map(|l| pending(l)).collect();
    let chunks = chunk_batch(batch, 16);
    // a + big 超限 → a 独占一块；big 自身超限自成一块且不被截断；c + d = 12 ≤ 16 同块。
    assert_eq!(chunk_sizes(&chunks), [1, 1, 2]);
    assert_eq!(
        chunk_bytes(&chunks),
        [
            lines[0].clone(),
            lines[1].clone(),
            [lines[2].clone(), lines[3].clone()].concat()
        ]
    );
}

#[test]
fn chunk_batch_edge_cases() {
    // 空批次 → 无块。
    assert!(chunk_batch(VecDeque::new(), 16).is_empty());
    // 上限不小于整批 → 恰好一块。
    let batch: VecDeque<Pending> = (0..3).map(|n| pending(&line(n))).collect();
    let chunks = chunk_batch(batch, 100);
    assert_eq!(chunk_sizes(&chunks), [3]);
    assert_eq!(chunk_bytes(&chunks), [[line(0), line(1), line(2)].concat()]);
    // 上限为 0 → 每行都"超限"，各自成块，顺序不变。
    let batch: VecDeque<Pending> = (0..3).map(|n| pending(&line(n))).collect();
    let chunks = chunk_batch(batch, 0);
    assert_eq!(chunk_sizes(&chunks), [1, 1, 1]);
    assert_eq!(chunk_bytes(&chunks), [line(0), line(1), line(2)]);
}

#[test]
fn append_to_file_creates_missing_parents_and_appends_to_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a/b/c/x.jsonl");
    append_to_file(&file, b"one\n", true).unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"one\n");
    append_to_file(&file, b"two\n", false).unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"one\ntwo\n");
}

#[test]
fn append_to_file_fails_when_a_parent_is_a_regular_file() {
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker");
    fs::write(&blocker, b"file").unwrap();
    assert!(append_to_file(&blocker.join("child.jsonl"), b"x\n", false).is_err());
    // 失败没有副作用：blocker 仍是原内容的普通文件。
    assert_eq!(fs::read(&blocker).unwrap(), b"file");
}

/// 只允许再写出 `budget` 字节的 writer：超出即报错，模拟一次写到一半失败的追加。
struct FailAfter<'a> {
    file: &'a File,
    budget: usize,
}

impl Write for FailAfter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.budget == 0 {
            return Err(std::io::Error::other("injected write failure"));
        }
        let written = self.file.write(&buf[..buf.len().min(self.budget)])?;
        self.budget -= written;
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// 写到一半失败（R32）：文件必须截回写入前的长度——否则半行留在盘上，下一次成功追加会接在它后面，
/// 两行拼成一条无法解析的行，之后的末尾半行修复也救不回来。
#[test]
fn write_chunk_rolls_back_to_the_original_length_after_a_partial_write_failure() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    fs::write(&path, b"{\"uuid\":\"a\"}\n").unwrap();
    // 与生产一致：追加模式打开（Windows 上这种句柄自己截不断文件，回滚须另开句柄）。
    let file = OpenOptions::new().append(true).open(&path).unwrap();
    let line = b"{\"uuid\":\"b\"}\n";

    // 只写出 2 字节就失败：原写入错误原样返回，半写的字节被截掉。
    let error = write_chunk(
        &mut FailAfter {
            file: &file,
            budget: 2,
        },
        &file,
        &path,
        line,
        false,
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "injected write failure");
    assert_eq!(
        fs::read(&path).unwrap(),
        b"{\"uuid\":\"a\"}\n",
        "partial bytes must be rolled back"
    );

    // 回滚之后同一个追加句柄照常可用：新行落在截回后的末尾，不会接在半行后面。
    write_chunk(&mut &file, &file, &path, line, false).unwrap();
    assert_eq!(
        fs::read(&path).unwrap(),
        b"{\"uuid\":\"a\"}\n{\"uuid\":\"b\"}\n"
    );
}

/// 写失败且两条截断路径也都被拒：仍返回**原写入错误**，截断失败只进 debug 日志，文件不变。
/// 构造：只读句柄 + 只读文件。
#[test]
fn write_chunk_returns_the_write_error_when_the_rollback_itself_fails() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    fs::write(&path, b"one\n").unwrap();
    set_read_only(&path, true);
    let file = OpenOptions::new().read(true).open(&path).unwrap();
    // 同一只读句柄上直接写的错误，作为"原写入错误"的参照。
    let direct = (&file).write_all(b"two\n").unwrap_err();
    assert!(
        OpenOptions::new().write(true).open(&path).is_err(),
        "前提：回滚用的写句柄也开不出来"
    );

    let error = write_chunk(&mut &file, &file, &path, b"two\n", false).unwrap_err();
    assert_eq!(
        error.to_string(),
        direct.to_string(),
        "the write error is returned, not the truncate error"
    );
    assert_eq!(fs::read(&path).unwrap(), b"one\n", "nothing was written");
    // 恢复可写，让 TempDir 能清理。
    set_read_only(&path, false);
}

#[cfg(windows)]
fn set_read_only(path: &Path, read_only: bool) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY, SetFileAttributesW,
    };
    let attributes = if read_only {
        FILE_ATTRIBUTE_READONLY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    assert_ne!(
        unsafe { SetFileAttributesW(wide.as_ptr(), attributes) },
        0,
        "SetFileAttributesW failed"
    );
}

#[cfg(unix)]
fn set_read_only(path: &Path, read_only: bool) {
    use std::os::unix::fs::PermissionsExt;
    let mode = if read_only { 0o444 } else { 0o644 };
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[tokio::test]
async fn enqueue_then_flush_writes_lines_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.jsonl");
    let engine = WriteEngine::new(NEVER, MAX_CHUNK_BYTES);

    let receipts: Vec<_> = (0..50)
        .map(|n| engine.enqueue(file.clone(), line(n)))
        .collect();
    assert_eq!(engine.pending_count(&file), 50);
    assert!(!file.exists());

    engine.flush_path(&file).await.unwrap();

    assert_eq!(engine.pending_count(&file), 0);
    assert_eq!(lines_of(&file), expected_lines(0..50));
    for rx in receipts {
        receipt(rx).await.unwrap();
    }
}

#[tokio::test]
async fn timer_drains_without_explicit_flush() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.jsonl");
    let engine = WriteEngine::new(Duration::from_millis(20), MAX_CHUNK_BYTES);

    let rx = engine.enqueue(file.clone(), line(1));
    // 入队本身不写盘。这一步不让出执行：current-thread 下定时器任务还没被轮询过，
    // 断言不依赖任何时间余量（原先 sleep(5 ms) 再查，对 20 ms 定时器只有 15 ms 余量）。
    assert_eq!(engine.pending_count(&file), 1);
    assert!(!file.exists());

    // 不调用 flush：轮询到定时器把这一行写出为止。
    assert_eq!(first_non_empty_line_count(&file).await, 1);
    assert_eq!(lines_of(&file), expected_lines(1..2));
    assert_eq!(engine.pending_count(&file), 0);
    receipt(rx).await.unwrap();
}

#[tokio::test]
async fn batches_accumulate_within_interval() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.jsonl");
    let engine = WriteEngine::new(Duration::from_millis(60), MAX_CHUNK_BYTES);

    let receipts: Vec<_> = (0..3)
        .map(|n| engine.enqueue(file.clone(), line(n)))
        .collect();
    assert_eq!(engine.pending_count(&file), 3);
    assert!(!file.exists());

    // 不调用 flush：轮询到定时器的那一次 drain 落地（见 first_non_empty_line_count）。
    // 一个 drain 窗口：三行同批写出——文件首次非空时就是完整的 3 行，不会逐行出现。
    assert_eq!(first_non_empty_line_count(&file).await, 3);
    assert_eq!(lines_of(&file), expected_lines(0..3));
    assert_eq!(engine.pending_count(&file), 0);
    for rx in receipts {
        receipt(rx).await.unwrap();
    }
}

#[tokio::test]
async fn chunking_keeps_all_lines_when_batch_exceeds_limit() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.jsonl");
    // 每行 11 字节（> 8），上限 16：任意两行都装不进同一块 → 3 块、每块 1 行。
    let engine = WriteEngine::new(NEVER, 16);
    let lines: Vec<Vec<u8>> = (0..3)
        .map(|n| format!("012345678{n}\n").into_bytes())
        .collect();
    assert!(lines.iter().all(|l| l.len() > 8));

    let receipts: Vec<_> = lines
        .iter()
        .cloned()
        .map(|l| engine.enqueue(file.clone(), l))
        .collect();
    engine.flush_path(&file).await.unwrap();

    assert_eq!(lines_of(&file), ["0123456780", "0123456781", "0123456782"]);
    for rx in receipts {
        receipt(rx).await.unwrap();
    }
}

#[tokio::test]
async fn io_failure_rejects_only_that_batch_and_does_not_block() {
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker");
    fs::write(&blocker, b"not a directory").unwrap();
    let bad_file = blocker.join("session.jsonl");
    let good_file = dir.path().join("session.jsonl");
    let engine = WriteEngine::new(NEVER, MAX_CHUNK_BYTES);

    let bad: Vec<_> = (0..3)
        .map(|n| engine.enqueue(bad_file.clone(), line(n)))
        .collect();
    let good = engine.enqueue(good_file.clone(), line(3));
    let err = engine.flush_all().await.unwrap_err();
    assert!(!err.is_empty());

    // 失败批次整批 reject（原因与 flush 报告的一致），不回队。
    for rx in bad {
        assert_eq!(receipt(rx).await, Err(err.clone()));
    }
    assert_eq!(engine.pending_count(&bad_file), 0);
    // 同一轮里的其他文件照常写出。
    receipt(good).await.unwrap();
    assert_eq!(lines_of(&good_file), expected_lines(3..4));

    // 后续入队 + flush 不受失败批次影响；失败批次也不重试（bad_file 不会出现）。
    let after = engine.enqueue(good_file.clone(), line(4));
    engine.flush_all().await.unwrap();
    receipt(after).await.unwrap();
    assert_eq!(lines_of(&good_file), expected_lines(3..5));
    assert!(!bad_file.exists());
}

#[tokio::test]
async fn fence_dir_drops_queued_writes_and_rejects_later_ones() {
    let dir = tempfile::tempdir().unwrap();
    let session_dir = dir.path().join("session");
    let file = session_dir.join("session.jsonl");
    let engine = WriteEngine::new(NEVER, MAX_CHUNK_BYTES);

    let rx1 = engine.enqueue(file.clone(), line(1));
    let rx2 = engine.enqueue(file.clone(), line(2));
    assert_eq!(engine.pending_count(&file), 2);

    engine.fence_dir(session_dir);
    assert_eq!(engine.pending_count(&file), 0);
    assert_eq!(receipt(rx1).await, Err(FENCED.to_owned()));
    assert_eq!(receipt(rx2).await, Err(FENCED.to_owned()));
    assert!(!file.exists());

    // 栅栏之后：不入队、立即 reject、flush 也不会把它写出来。
    let rx3 = engine.enqueue(file.clone(), line(3));
    assert_eq!(engine.pending_count(&file), 0);
    assert_eq!(receipt(rx3).await, Err(FENCED.to_owned()));
    engine.flush_path(&file).await.unwrap();
    engine.flush_all().await.unwrap();
    assert!(!file.exists());
}

#[tokio::test]
async fn fence_dir_matches_whole_path_components_only() {
    let dir = tempfile::tempdir().unwrap();
    // 两个目录共享前缀 `sess`，但只有 `sess` 被栅栏。
    let fenced_dir = dir.path().join("sess");
    let sibling_dir = dir.path().join("sess2");
    let fenced_file = fenced_dir.join("x.jsonl");
    let sibling_file = sibling_dir.join("x.jsonl");
    let engine = WriteEngine::new(NEVER, MAX_CHUNK_BYTES);

    let rx_fenced = engine.enqueue(fenced_file.clone(), line(1));
    let rx_sibling = engine.enqueue(sibling_file.clone(), line(2));
    engine.fence_dir(fenced_dir.clone());

    assert_eq!(receipt(rx_fenced).await, Err(FENCED.to_owned()));
    assert_eq!(engine.pending_count(&fenced_file), 0);
    assert_eq!(engine.pending_count(&sibling_file), 1);

    engine.flush_all().await.unwrap();
    receipt(rx_sibling).await.unwrap();
    assert!(!fenced_file.exists());
    assert_eq!(lines_of(&sibling_file), expected_lines(2..3));

    // 栅栏目录之下的更深层路径同样被拦住；其上级不受影响。
    let deep = engine.enqueue(fenced_dir.join("a/b/c.jsonl"), line(3));
    assert_eq!(receipt(deep).await, Err(FENCED.to_owned()));
    let parent = dir.path().join("other.jsonl");
    let rx_parent = engine.enqueue(parent.clone(), line(4));
    engine.flush_path(&parent).await.unwrap();
    receipt(rx_parent).await.unwrap();
    assert_eq!(lines_of(&parent), expected_lines(4..5));
}

#[tokio::test]
async fn flush_path_creates_missing_parent_directories() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a/b/c/d/session.jsonl");
    let engine = WriteEngine::new(NEVER, MAX_CHUNK_BYTES);

    let rx = engine.enqueue(file.clone(), line(1));
    engine.flush_path(&file).await.unwrap();

    receipt(rx).await.unwrap();
    assert_eq!(lines_of(&file), expected_lines(1..2));
    assert_eq!(engine.pending_count(&file), 0);
}

#[tokio::test]
async fn cancelling_flush_leaves_the_batch_with_the_write_task() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("cancelled.jsonl");
    let engine = WriteEngine::new(NEVER, MAX_CHUNK_BYTES);
    let mut receipts = Vec::new();
    for n in 0..2 {
        receipts.push(engine.enqueue(file.clone(), line(n)));
    }

    // 只让 flush 完成首次 poll（spawn 出写入任务）后立即取消；批次与回执不能随 future 丢弃。
    let _ = tokio::time::timeout(Duration::from_micros(1), engine.flush_path(&file)).await;
    for receipt in receipts {
        receipt
            .await
            .expect("the write task must keep the receipt sender")
            .expect("the queued lines must be written");
    }
    assert_eq!(lines_of(&file), expected_lines(0..2));
}

#[tokio::test]
async fn flush_all_drains_every_file() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.jsonl");
    let b = dir.path().join("sub/b.jsonl");
    let engine = WriteEngine::new(NEVER, MAX_CHUNK_BYTES);

    let receipts: Vec<_> = [
        engine.enqueue(a.clone(), line(1)),
        engine.enqueue(b.clone(), line(2)),
        engine.enqueue(a.clone(), line(3)),
    ]
    .into();
    assert_eq!(engine.pending_count(&a), 2);
    assert_eq!(engine.pending_count(&b), 1);

    engine.flush_all().await.unwrap();

    assert_eq!(engine.pending_count(&a), 0);
    assert_eq!(engine.pending_count(&b), 0);
    assert_eq!(
        lines_of(&a),
        expected_lines(1..2)
            .into_iter()
            .chain(expected_lines(3..4))
            .collect::<Vec<_>>()
    );
    assert_eq!(lines_of(&b), expected_lines(2..3));
    for rx in receipts {
        receipt(rx).await.unwrap();
    }
}

#[tokio::test]
async fn flush_path_only_drains_its_file_and_rearms_the_timer_for_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.jsonl");
    let b = dir.path().join("b.jsonl");
    let engine = WriteEngine::new(Duration::from_millis(20), MAX_CHUNK_BYTES);

    let rx_a = engine.enqueue(a.clone(), line(1));
    let rx_b = engine.enqueue(b.clone(), line(2));

    engine.flush_path(&a).await.unwrap();

    assert_eq!(lines_of(&a), expected_lines(1..2));
    receipt(rx_a).await.unwrap();
    // b 仍在排队；flush_path 取走了定时器，必须为剩余队列重新武装，否则 b 永远不会写出。
    assert_eq!(engine.pending_count(&b), 1);
    assert!(!b.exists());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(lines_of(&b), expected_lines(2..3));
    receipt(rx_b).await.unwrap();
}

#[tokio::test]
async fn flush_path_writes_lines_enqueued_while_it_is_draining() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.jsonl");
    let engine = WriteEngine::new(NEVER, MAX_CHUNK_BYTES);
    // 8 行 × 16 KiB：第一批足够大，flush 一定会停在 spawn_blocking 的 await 上。
    let receipts: Vec<_> = (0..8)
        .map(|n| {
            engine.enqueue(
                file.clone(),
                format!("{n:05}{}\n", "x".repeat(16 * 1024)).into_bytes(),
            )
        })
        .collect();
    let flusher = engine.clone();
    let target = file.clone();
    let flush = tokio::spawn(async move { flusher.flush_path(&target).await });
    // current-thread 下 yield 必先推进已 spawn 的任务：flush 取走前 8 行并阻塞在追加写上。
    tokio::task::yield_now().await;
    let late = engine.enqueue(file.clone(), line(999));
    flush.await.unwrap().unwrap();

    assert_eq!(engine.pending_count(&file), 0);
    let lines = lines_of(&file);
    assert_eq!(lines.len(), 9);
    assert_eq!(lines.last().map(String::as_str), Some("line-00999"));
    for rx in receipts {
        receipt(rx).await.unwrap();
    }
    receipt(late).await.unwrap();
}

#[tokio::test]
async fn wait_active_drain_blocks_until_the_drain_lock_is_released() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.jsonl");
    let engine = WriteEngine::new(NEVER, MAX_CHUNK_BYTES);
    let rx = engine.enqueue(file.clone(), line(1));

    // 模拟一个进行中的 drain：它持有 drain 锁直到写完。
    let in_progress = engine.inner.drain_lock.lock().await;
    assert!(
        tokio::time::timeout(Duration::from_millis(20), engine.wait_active_drain())
            .await
            .is_err()
    );

    drop(in_progress);
    tokio::time::timeout(Duration::from_millis(20), engine.wait_active_drain())
        .await
        .expect("drain lock released");
    // 未被 drain 过的条目仍在队列里（wait_active_drain 只等在途 drain，不主动排空）。
    assert_eq!(engine.pending_count(&file), 1);
    engine.flush_path(&file).await.unwrap();
    receipt(rx).await.unwrap();
    assert_eq!(lines_of(&file), expected_lines(1..2));
}
