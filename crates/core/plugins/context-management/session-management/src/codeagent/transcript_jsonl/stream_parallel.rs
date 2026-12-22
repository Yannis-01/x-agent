//! 现代 JSONL 全量正向读取的流水线并行解析：读线程按批切出完整行块，工作线程并行解析，
//! 消费端按文件顺序重排并补齐缺失行内修订号。仅用于无过滤/无限额的现代文件（首条记录带
//! 行内修订号且不是分支），其余情况回退到串行 `ForwardBatches`，语义保持一致。

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use context_management_contracts::transcript::ReadChunkExt;
use context_management_contracts::transcript::transcript::{
    EntryRecord, ReadChunk, ReadDirection, ReadStreamParams, Revision, TranscriptError,
};
use core_contracts::SessionId;

use super::format::parse_record;
use super::stream::{READ_BUFFER_BYTES, io_error, log_partial_tail, strip_line_end};

/// 并行解析的最小文件大小：小文件串行更快，避免线程/切块开销。
pub(super) const PARALLEL_MIN_BYTES: u64 = 1024 * 1024;
/// 并行工作线程上限：冷启动转录解析主要受 JSON 反序列化 CPU 限制。
const MAX_WORKERS: usize = 16;
/// 同时在途的解析任务块上限：限制预读的 `EntryValue` 内存，同时让工作线程持续有活可干。
const TASK_WINDOW: usize = 32;
/// 同时在途的原始行字节上限：按批次数限流无法约束大条目文件，这里再按字节封顶。
const MAX_IN_FLIGHT_BYTES: usize = 16 * 1024 * 1024;
/// 单个任务块的原始行字节上限：超限时提前切块，避免单块把在途预算整体撑爆。
const MAX_BLOCK_BYTES: usize = 1024 * 1024;
/// 缺失行内修订号的记录：由消费端按已解析记录数顺序补齐。
const MISSING_REVISION: Revision = Revision::MAX;

type BatchItem = Result<Vec<EntryRecord>, TranscriptError>;

struct WorkBlock {
    sequence: u64,
    lines: Vec<u8>,
}

struct ParsedBlock {
    sequence: u64,
    records: Vec<EntryRecord>,
    bytes: usize,
}

/// 判断读取参数与文件规模是否适合并行全量正向读取。
pub(super) fn eligible(path: &Path, params: &ReadStreamParams, chunk: ReadChunk) -> bool {
    if !matches!(params.direction, ReadDirection::Forward)
        || params.select.is_some()
        || params.key_values.is_some()
        || params.range.from != 0
        || params.range.to.is_some()
        || params.range.limit.is_some()
        || params.limit.is_some()
        || params.skip_file_history_snapshots
        || chunk.max_bytes().is_some()
        || chunk.max_entries().is_none()
    {
        return false;
    }
    std::fs::metadata(path)
        .map(|metadata| metadata.len() >= PARALLEL_MIN_BYTES)
        .unwrap_or(false)
}

/// 任务型并行正向流：文件读取在消费线程按块推进，工作线程并行解析，消费端按序号重排。
pub(super) struct ParallelForward {
    reader: BufReader<File>,
    path: PathBuf,
    session_id: SessionId,
    batch_size: usize,
    work_sender: Option<SyncSender<WorkBlock>>,
    result_receiver: Option<Receiver<ParsedBlock>>,
    handles: Vec<JoinHandle<()>>,
    next_yield: u64,
    next_dispatch: u64,
    dispatched_end: bool,
    pending: BTreeMap<u64, ParsedBlock>,
    window: usize,
    in_flight_bytes: usize,
    parsed: Revision,
    error: Option<(u64, TranscriptError)>,
    done: bool,
}

impl ParallelForward {
    pub(super) fn new(
        path: PathBuf,
        session_id: SessionId,
        chunk: ReadChunk,
    ) -> Result<Self, TranscriptError> {
        let file = File::open(&path).map_err(|error| io_error(&session_id, error))?;
        let batch_size = chunk.max_entries().unwrap_or(256).max(1);
        let workers = std::thread::available_parallelism()
            .map(|value| value.get())
            .unwrap_or(1)
            .min(MAX_WORKERS);
        let window = TASK_WINDOW;
        let (work_sender, work_receiver) = mpsc::sync_channel(window);
        let work_receiver = Arc::new(Mutex::new(work_receiver));
        let (result_sender, result_receiver) = mpsc::sync_channel(window);
        let mut handles = Vec::with_capacity(workers);
        let mut spawn_error = None;
        for index in 0..workers {
            let receiver = Arc::clone(&work_receiver);
            let sender = result_sender.clone();
            match thread::Builder::new()
                .name(format!("codeagent-transcript-read-{index}"))
                .spawn(move || worker_loop(&receiver, &sender))
            {
                Ok(handle) => handles.push(handle),
                Err(error) => {
                    spawn_error = Some(error);
                    break;
                }
            }
        }
        drop(result_sender);
        if let Some(error) = spawn_error {
            drop(work_sender);
            drop(result_receiver);
            for handle in handles {
                let _ = handle.join();
            }
            return Err(TranscriptError::BackendError {
                session_id: session_id.as_str().to_owned(),
                reason: format!("parallel reader spawn failed: {error}"),
            });
        }
        Ok(Self {
            reader: BufReader::with_capacity(READ_BUFFER_BYTES, file),
            path,
            session_id,
            batch_size,
            work_sender: Some(work_sender),
            result_receiver: Some(result_receiver),
            handles,
            next_yield: 0,
            next_dispatch: 0,
            dispatched_end: false,
            pending: BTreeMap::new(),
            window,
            in_flight_bytes: 0,
            parsed: 0,
            error: None,
            done: false,
        })
    }

    /// 读取并投递任务块，保持「已投递 - 已产出」不超过窗口，限制预读内存。
    fn fill_window(&mut self) {
        while !self.dispatched_end
            && self.next_dispatch.saturating_sub(self.next_yield) < self.window as u64
            && (self.in_flight_bytes == 0 || self.in_flight_bytes < MAX_IN_FLIGHT_BYTES)
        {
            if !self.dispatch_one() {
                break;
            }
        }
    }

    fn dispatch_one(&mut self) -> bool {
        let mut lines = Vec::new();
        let mut line = Vec::new();
        let mut count = 0_usize;
        while count < self.batch_size && lines.len() < MAX_BLOCK_BYTES {
            line.clear();
            let read = match self.reader.read_until(b'\n', &mut line) {
                Ok(read) => read,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => {
                    self.error = Some((self.next_dispatch, io_error(&self.session_id, error)));
                    self.dispatched_end = true;
                    return false;
                }
            };
            if read == 0 {
                self.dispatched_end = true;
                break;
            }
            if !line.ends_with(b"\n") {
                log_partial_tail(&self.path);
                self.dispatched_end = true;
                break;
            }
            lines.extend_from_slice(&line);
            count += 1;
        }
        if lines.is_empty() {
            self.dispatched_end = true;
            return false;
        }
        let sequence = self.next_dispatch;
        self.next_dispatch = self.next_dispatch.saturating_add(1);
        self.in_flight_bytes = self.in_flight_bytes.saturating_add(lines.len());
        let Some(sender) = self.work_sender.as_ref() else {
            self.dispatched_end = true;
            return false;
        };
        if sender.send(WorkBlock { sequence, lines }).is_err() {
            self.error = Some((
                sequence,
                TranscriptError::BackendError {
                    session_id: self.session_id.as_str().to_owned(),
                    reason: "parallel reader workers stopped".to_owned(),
                },
            ));
            self.dispatched_end = true;
            return false;
        }
        true
    }

    fn next_batch(&mut self) -> Option<BatchItem> {
        loop {
            self.fill_window();
            if let Some(block) = self.pending.remove(&self.next_yield) {
                self.in_flight_bytes = self.in_flight_bytes.saturating_sub(block.bytes);
                self.next_yield = self.next_yield.saturating_add(1);
                let mut records = block.records;
                if records.is_empty() {
                    continue;
                }
                for record in &mut records {
                    if record.revision == MISSING_REVISION {
                        record.revision = self.parsed;
                    }
                    self.parsed = self.parsed.saturating_add(1);
                }
                return Some(Ok(records));
            }
            if self.next_yield >= self.next_dispatch {
                self.done = true;
                if let Some((sequence, error)) = self.error.take()
                    && sequence == self.next_yield
                {
                    return Some(Err(error));
                }
                return None;
            }
            let Some(receiver) = self.result_receiver.as_ref() else {
                self.done = true;
                return None;
            };
            match receiver.recv() {
                Ok(block) => {
                    self.pending.insert(block.sequence, block);
                }
                Err(_) => {
                    self.done = true;
                    if let Some((sequence, error)) = self.error.take()
                        && sequence == self.next_yield
                    {
                        return Some(Err(error));
                    }
                    return Some(Err(TranscriptError::BackendError {
                        session_id: self.session_id.as_str().to_owned(),
                        reason: "parallel reader workers stopped unexpectedly".to_owned(),
                    }));
                }
            }
        }
    }
}

impl Iterator for ParallelForward {
    type Item = BatchItem;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        match self.next_batch() {
            Some(item) => Some(item),
            None => {
                self.done = true;
                None
            }
        }
    }
}

impl Drop for ParallelForward {
    fn drop(&mut self) {
        self.work_sender.take();
        self.result_receiver.take();
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
    }
}

fn worker_loop(receiver: &Mutex<Receiver<WorkBlock>>, sender: &SyncSender<ParsedBlock>) {
    loop {
        let work = {
            let guard = match receiver.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.recv()
        };
        let Ok(work) = work else {
            return;
        };
        let mut records = Vec::new();
        let bytes = work.lines.len();
        for line in work.lines.split_inclusive(|byte| *byte == b'\n') {
            if !line.ends_with(b"\n") {
                continue;
            }
            let text = strip_line_end(line);
            if let Some(record) = parse_record(text, MISSING_REVISION) {
                records.push(record);
            }
        }
        if sender
            .send(ParsedBlock {
                sequence: work.sequence,
                records,
                bytes,
            })
            .is_err()
        {
            return;
        }
    }
}
