//! transcript-jsonl 的单写者批量写队列。
//!
//! 后端对每个 JSONL 文件的追加写都经由此引擎：每文件一个 FIFO 队列，全局唯一的定时器
//! 到点（[`FLUSH_INTERVAL`]）把所有队列整批取出、按行拼块（≤ [`MAX_CHUNK_BYTES`]）、逐块
//! 追加到文件。每个入队方拿到一个 oneshot 回执：写出成功 `Ok(())`；写入失败
//! `Err(io 错误字符串)`；被删除栅栏丢弃 `Err("delete fenced")`。失败的批次不回队、
//! 不重试、不堵塞后续批次；追加中途失败时文件截回写入前的长度，盘上不留半行。
//!
//! 并发模型：
//! - `drain_lock`（tokio 互斥锁）保证单写者：定时器 drain、[`WriteEngine::flush_path`]、
//!   [`WriteEngine::flush_all`] 的整个临界区都在这把锁内串行执行；
//! - `queues` / `timer` / `fenced_dirs` 是 `std::sync` 锁，只在同步代码段内短暂持有，
//!   绝不跨越 `.await`；唯一允许的嵌套顺序是 `queues` → `fenced_dirs`；
//! - 删除栅栏：[`WriteEngine::fence_dir`] 登记目录并整批 reject 其下文件的排队批次；
//!   之后对这些文件的 [`WriteEngine::enqueue`] 不入队、立即返回已 reject 的回执。
//!
//! [`WriteEngine::enqueue`] 会 `tokio::spawn` 定时器，因此它和所有 `async` 方法都必须在
//! tokio 运行时内调用。

use std::collections::{HashMap, VecDeque};
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time::sleep;

const LOG_TARGET: &str = "codeagent_transcript_jsonl";

/// 删除栅栏 reject 回执时使用的原因字符串。
const DELETE_FENCED: &str = "delete fenced";

/// 默认刷写间隔（设计稿 `FLUSH_INTERVAL_MS = 100`）。
pub const FLUSH_INTERVAL: Duration = Duration::from_millis(100);

/// 单次追加写的字节上限（设计稿 `MAX_CHUNK = 100MB`）；超出的批次按行边界切块。
pub const MAX_CHUNK_BYTES: usize = 100 * 1024 * 1024;

/// 写入结果回执的发送端。
type Receipt = oneshot::Sender<Result<(), String>>;

/// 一条待写行及其回执。
struct Pending {
    line: Vec<u8>,
    receipt: Receipt,
    sync: bool,
}

/// 所有克隆共享的引擎状态。
struct Inner {
    flush_interval: Duration,
    max_chunk_bytes: usize,
    /// 每文件的 FIFO 队列；drain 时整批取走，队列里的条目一定尚未写出。
    queues: Mutex<HashMap<PathBuf, VecDeque<Pending>>>,
    /// 全局唯一的定时器句柄；`None` 表示未武装。
    timer: Mutex<Option<JoinHandle<()>>>,
    /// 已栅栏（删除）的目录，只增不减。
    fenced_dirs: RwLock<Vec<PathBuf>>,
    /// 单写者锁：所有 drain / flush 的临界区都在其内。
    drain_lock: tokio::sync::Mutex<()>,
}

/// 单写者批量写队列；`Clone` 共享同一份状态。
#[derive(Clone)]
pub struct WriteEngine {
    inner: Arc<Inner>,
}

impl WriteEngine {
    /// `flush_interval`：入队后到下一次定时 drain 的延迟（`Duration::ZERO` 表示入队后立即
    /// drain，几乎不做批量）。`max_chunk_bytes`：单次追加写的字节上限。
    pub fn new(flush_interval: Duration, max_chunk_bytes: usize) -> Self {
        Self {
            inner: Arc::new(Inner {
                flush_interval,
                max_chunk_bytes,
                queues: Mutex::new(HashMap::new()),
                timer: Mutex::new(None),
                fenced_dirs: RwLock::new(Vec::new()),
                drain_lock: tokio::sync::Mutex::new(()),
            }),
        }
    }

    /// 把一行（须已含 `\n`）排入 `file` 的队列并返回回执；首次入队（无定时器）时武装定时器。
    ///
    /// 回执：写出成功 `Ok(())`；写入失败 `Err(io 错误字符串)`；被删除栅栏丢弃
    /// `Err("delete fenced")`。`file` 已在栅栏目录下时不入队，立即返回已 reject 的回执。
    /// 必须在 tokio 运行时内调用（会 `tokio::spawn` 定时器）。
    pub fn enqueue(&self, file: PathBuf, line: Vec<u8>) -> oneshot::Receiver<Result<(), String>> {
        self.enqueue_inner(file, line, false)
    }

    /// 与普通条目按同一 FIFO 写入，所在块同步到存储后才发送回执。
    pub(super) fn enqueue_synced(
        &self,
        file: PathBuf,
        line: Vec<u8>,
    ) -> oneshot::Receiver<Result<(), String>> {
        self.enqueue_inner(file, line, true)
    }

    fn enqueue_inner(
        &self,
        file: PathBuf,
        line: Vec<u8>,
        sync: bool,
    ) -> oneshot::Receiver<Result<(), String>> {
        let (tx, rx) = oneshot::channel();
        // 栅栏检查与入队同在 queues 锁内，和 fence_dir 的"登记 + 清队"互斥，二者必有先后。
        let mut queues = self.inner.queues.lock().unwrap();
        if fenced_by(&self.inner.fenced_dirs.read().unwrap(), &file) {
            drop(queues);
            let _ = tx.send(Err(DELETE_FENCED.to_owned()));
            return rx;
        }
        queues.entry(file).or_default().push_back(Pending {
            line,
            receipt: tx,
            sync,
        });
        drop(queues);
        self.arm_timer();
        rx
    }

    /// `file` 队列中尚未写出的条目数（已被 drain 取走、正在写的条目不计）。
    pub fn pending_count(&self, file: &Path) -> usize {
        self.inner
            .queues
            .lock()
            .unwrap()
            .get(file)
            .map_or(0, VecDeque::len)
    }

    /// 删除栅栏：登记 `dir`，把 `file.starts_with(dir)` 的排队批次整批丢弃并 reject
    /// `Err("delete fenced")`；此后对这些文件的 [`Self::enqueue`] 立即返回已 reject 的回执。
    ///
    /// 正在追加写的批次不会被中断：删除方应随后调用 [`Self::wait_active_drain`]，
    /// 等它写完再删除文件。栅栏只增不减。
    pub fn fence_dir(&self, dir: PathBuf) {
        let mut queues = self.inner.queues.lock().unwrap();
        self.inner.fenced_dirs.write().unwrap().push(dir.clone());
        queues.retain(|file, queue| {
            if file.starts_with(&dir) {
                tracing::debug!(
                    target: LOG_TARGET,
                    path = %file.display(),
                    "dropped queued batch: delete fenced"
                );
                reject_all(
                    std::mem::take(queue)
                        .into_iter()
                        .map(|pending| pending.receipt),
                    DELETE_FENCED,
                );
                false
            } else {
                true
            }
        });
    }

    /// 四步 flush：取走定时器 → 等 drain 锁（在途 drain 写完）→ 立即 drain `file` →
    /// 循环直到它的队列为空（期间新入队的也写出）。返回期间该文件的首个写入错误，无则 `Ok`。
    ///
    /// 其他文件的队列不受影响；若仍有排队则重新武装定时器。
    pub async fn flush_path(&self, file: &Path) -> Result<(), String> {
        // 写入任务独立托管：调用方取消 flush 时，已出队的批次仍会写完，不会随 future 丢弃。
        let engine = self.clone();
        let file = file.to_path_buf();
        tokio::spawn(async move { engine.flush_inner(Some(&file)).await })
            .await
            .map_err(|error| format!("flush task failed: {error}"))?
    }

    /// 同 [`Self::flush_path`]，但 drain 所有文件直到全部队列为空。返回首个写入错误。
    ///
    /// 后端按会话 flush（`flush_path`），本方法目前没有生产调用方，仅供测试。
    pub async fn flush_all(&self) -> Result<(), String> {
        let engine = self.clone();
        tokio::spawn(async move { engine.flush_inner(None).await })
            .await
            .map_err(|error| format!("flush task failed: {error}"))?
    }

    /// 等待在途 drain / flush 结束（即拿到单写者锁）。不主动排空队列。
    pub async fn wait_active_drain(&self) {
        let _writer = self.inner.drain_lock.lock().await;
    }

    /// 若未武装则启动唯一的定时器：到点执行一次 [`Self::drain`]。
    fn arm_timer(&self) {
        let mut timer = self.inner.timer.lock().unwrap();
        if timer.is_some() {
            return;
        }
        let engine = self.clone();
        // 持 timer 锁 spawn：检查与登记必须原子。新任务若抢先运行也只会在 take_timer 上
        // 短暂等锁，本函数返回后即释放，不会死锁。
        *timer = Some(tokio::spawn(async move {
            sleep(engine.inner.flush_interval).await;
            engine.drain().await;
        }));
    }

    /// 取走槽位里的定时器句柄（不 abort；句柄被丢弃即任务脱离）。
    fn take_timer(&self) -> Option<JoinHandle<()>> {
        self.inner.timer.lock().unwrap().take()
    }

    /// 是否还有任何文件在排队。
    fn any_pending(&self) -> bool {
        self.inner
            .queues
            .lock()
            .unwrap()
            .values()
            .any(|queue| !queue.is_empty())
    }

    /// 定时器到点的一次 drain（单遍）：取出全部队列 → 逐文件写 → 仍有排队则重新武装。
    async fn drain(&self) {
        // 先把句柄从槽位取走：本次 drain 期间的新入队会武装下一只定时器；
        // 也保证槽位里的句柄永远不会指向正在写的任务。
        let _ = self.take_timer();
        let _writer = self.inner.drain_lock.lock().await;
        self.drain_pass(None).await;
        if self.any_pending() {
            self.arm_timer();
        }
    }

    /// flush 的实现：`only` 为 `Some(file)` 时只排空该文件，为 `None` 时排空全部。
    async fn flush_inner(&self, only: Option<&Path>) -> Result<(), String> {
        // ① 取走定时器：后续入队可以武装新的，本次 flush 自己的 drain 不必等到点。
        let timer = self.take_timer();
        // ② 等在途 drain 写完，并持锁到底。
        let _writer = self.inner.drain_lock.lock().await;
        // 拿到锁之后再 abort：此时定时器任务只可能在睡眠或等锁，绝不会正在写（写都在锁内），
        // 因此 abort 不会打断进行中的 drain、不会丢回执。
        if let Some(handle) = timer {
            handle.abort();
        }
        let mut first_error = None;
        // ③ ④ 反复 drain 直到范围内队列为空：flush 期间新入队的条目也要写出。
        loop {
            let (taken, error) = self.drain_pass(only).await;
            first_error = first_error.or(error);
            if taken == 0 {
                break;
            }
        }
        // flush_path 只排空了一个文件：其余文件的队列需要定时器兜底。
        if self.any_pending() {
            self.arm_timer();
        }
        match first_error {
            Some(reason) => Err(reason),
            None => Ok(()),
        }
    }

    /// 单遍 drain：整批取出范围内（`only` 为 `None` 时为全部）的队列并逐文件写出。
    /// 返回（取出的批次数，首个写入错误）。
    async fn drain_pass(&self, only: Option<&Path>) -> (usize, Option<String>) {
        let batches = self.take_batches(only);
        let taken = batches.len();
        // 在取出批次之后读栅栏：与 fence_dir 的"登记 + 清队"互斥，取出来的批次若已被
        // 栅栏覆盖（取出与登记之间发生了 fence_dir）就在这里丢弃，不会落盘。
        let fenced = self.inner.fenced_dirs.read().unwrap().clone();
        let mut first_error = None;
        for (file, batch) in batches {
            if fenced_by(&fenced, &file) {
                tracing::debug!(
                    target: LOG_TARGET,
                    path = %file.display(),
                    "dropped queued batch: delete fenced"
                );
                reject_all(
                    batch.into_iter().map(|pending| pending.receipt),
                    DELETE_FENCED,
                );
                continue;
            }
            if let Err(reason) = self.write_batch(&file, batch).await {
                first_error.get_or_insert(reason);
            }
        }
        (taken, first_error)
    }

    /// 整批取出范围内的队列（`remove` / `mem::take`，队列里不再留副本）。
    fn take_batches(&self, only: Option<&Path>) -> Vec<(PathBuf, VecDeque<Pending>)> {
        let mut queues = self.inner.queues.lock().unwrap();
        match only {
            Some(file) => queues
                .remove(file)
                .map(|batch| (file.to_path_buf(), batch))
                .into_iter()
                .collect(),
            None => std::mem::take(&mut *queues).into_iter().collect(),
        }
    }

    /// 把一个文件的一批行切块并逐块追加；成功的块立即回执 `Ok`。
    /// 任一块失败：该块及其后所有块回执 `Err(原因)`，不再尝试剩余块，返回该原因。
    async fn write_batch(&self, file: &Path, batch: VecDeque<Pending>) -> Result<(), String> {
        let mut chunks = chunk_batch(batch, self.inner.max_chunk_bytes).into_iter();
        while let Some(Chunk {
            bytes,
            receipts,
            sync,
        }) = chunks.next()
        {
            let path = file.to_path_buf();
            let failure = match spawn_blocking(move || append_to_file(&path, &bytes, sync)).await {
                Ok(Ok(())) => None,
                Ok(Err(err)) => Some(err.to_string()),
                Err(join_err) => Some(format!("append task failed: {join_err}")),
            };
            let Some(reason) = failure else {
                for tx in receipts {
                    let _ = tx.send(Ok(()));
                }
                continue;
            };
            tracing::error!(
                target: LOG_TARGET,
                path = %file.display(),
                error = %reason,
                "append failed; rejecting the rest of the batch"
            );
            reject_all(
                receipts
                    .into_iter()
                    .chain(chunks.flat_map(|chunk| chunk.receipts)),
                &reason,
            );
            return Err(reason);
        }
        Ok(())
    }
}

/// `file` 是否落在任一栅栏目录之下（按路径分量比较，`/a` 不覆盖 `/ab`）。
fn fenced_by(fenced: &[PathBuf], file: &Path) -> bool {
    fenced.iter().any(|dir| file.starts_with(dir))
}

/// 把一批回执全部 reject；接收方已放弃（send 失败）则忽略。
fn reject_all(receipts: impl IntoIterator<Item = Receipt>, reason: &str) {
    for tx in receipts {
        let _ = tx.send(Err(reason.to_owned()));
    }
}

/// 把一批行按顺序拼成若干块：贪心装入，再装一行就会超过 `max_chunk_bytes` 时开新块；
/// 单行自身超过上限时独自成块（绝不截断）。空批次返回空。
#[derive(Default)]
struct Chunk {
    bytes: Vec<u8>,
    receipts: Vec<Receipt>,
    sync: bool,
}

fn chunk_batch(batch: VecDeque<Pending>, max_chunk_bytes: usize) -> Vec<Chunk> {
    let mut chunks = Vec::new();
    let mut chunk = Chunk::default();
    for Pending {
        line,
        receipt,
        sync,
    } in batch
    {
        if !chunk.bytes.is_empty() && chunk.bytes.len() + line.len() > max_chunk_bytes {
            chunks.push(std::mem::take(&mut chunk));
        }
        chunk.bytes.extend_from_slice(&line);
        chunk.receipts.push(receipt);
        chunk.sync |= sync;
    }
    if !chunk.receipts.is_empty() {
        chunks.push(chunk);
    }
    chunks
}

/// 以追加模式把 `bytes` 写入 `path`（不存在则创建，unix 下新文件 0o600）。
/// 父目录不存在（`NotFound`）时创建父目录（unix 下 0o700）后重试一次；其他错误直接返回。
/// 写入中途失败时文件被截回写入前的长度（见 [`write_chunk`]），不留半行。
/// 只同步包含幂等追加的块。普通 flush 仍只排空队列。
fn append_to_file(path: &Path, bytes: &[u8], sync: bool) -> std::io::Result<()> {
    match open_append(path) {
        Ok(file) => write_chunk(&mut &file, &file, path, bytes, sync),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            if let Some(parent) = path.parent() {
                create_private_dir_all(parent)?;
            }
            let file = open_append(path)?;
            write_chunk(&mut &file, &file, path, bytes, sync)
        }
        Err(err) => Err(err),
    }
}

/// 经 `writer` 把一块 `bytes` 追加到位于 `path` 的 `file` 末尾（R32）：先记下原长度，写入失败时把
/// 文件截回原长度，再返回**原写入错误**。不回滚的话半行会留在盘上，下一次成功追加接在它后面，
/// 两行拼成一条无法解析的行，之后的末尾半行修复也救不回来。截断本身失败只记 debug（文件可能留有
/// 半行），不掩盖写入错误。
///
/// `writer` 与 `file` 分开给出只是为了可测：生产调用方传文件自身，测试传入"写若干字节后报错"的
/// writer 来模拟写到一半失败。
fn write_chunk(
    writer: &mut impl Write,
    file: &File,
    path: &Path,
    bytes: &[u8],
    sync: bool,
) -> std::io::Result<()> {
    let original_len = file.metadata()?.len();
    let written = writer
        .write_all(bytes)
        .and_then(|()| if sync { file.sync_data() } else { Ok(()) });
    if let Err(error) = written {
        if let Err(truncate_error) = truncate_to(file, path, original_len) {
            tracing::debug!(
                target: LOG_TARGET,
                path = %path.display(),
                error = %truncate_error,
                "rolling back a failed append failed; a partial line may remain"
            );
        }
        return Err(error);
    }
    Ok(())
}

/// 把文件截回 `len`：先用写入句柄；它没有截断权限时再以写权限另开一个句柄截断。Windows 的追加
/// 句柄只有 `FILE_APPEND_DATA`、没有 `FILE_WRITE_DATA`，`SetEndOfFile` 会被拒，回滚只能走第二条路
/// （同一进程内另开句柄可行：std 打开文件时一律带 `FILE_SHARE_WRITE`）。两条都失败时把两个原因
/// 并在一起返回。
fn truncate_to(file: &File, path: &Path, len: u64) -> std::io::Result<()> {
    file.set_len(len).or_else(|first| {
        OpenOptions::new()
            .write(true)
            .open(path)
            .and_then(|handle| handle.set_len(len))
            .map_err(|second| std::io::Error::new(second.kind(), format!("{first}; {second}")))
    })
}

/// 以追加模式打开（不存在则创建）；unix 下新建文件权限 0o600，已有文件权限不变。
/// 追加句柄保证每次写都落在文件末尾；Windows 下它没有截断权限（见 [`truncate_to`]）。
#[cfg(unix)]
fn open_append(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)
}

/// 以追加模式打开（不存在则创建）；Windows 忽略权限位。
#[cfg(not(unix))]
fn open_append(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().append(true).create(true).open(path)
}

/// 递归创建目录；unix 下新建目录权限 0o700。
#[cfg(unix)]
pub(super) fn create_private_dir_all(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// 递归创建目录；Windows 忽略权限位。
#[cfg(not(unix))]
pub(super) fn create_private_dir_all(path: &Path) -> std::io::Result<()> {
    DirBuilder::new().recursive(true).create(path)
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/transcript_jsonl/write_engine/tests.rs"]
mod tests;
