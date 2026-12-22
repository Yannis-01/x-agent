//! transcript-jsonl 的流式读取：按固定大小的读缓冲逐行读文件（正向）或按块从文件尾部回扫（反向），
//! 逐条解析、过滤并按 `ReadChunk` 分批产出。
//!
//! - **内存有界**：正向用 `BufReader`（[`READ_BUFFER_BYTES`]）逐行读取，反向每次读一个
//!   [`READ_BUFFER_BYTES`] 块并从右往左切行；同一时刻只驻留一个读块、一条待解析行与一个待交付批次。
//!   单行可以超过读缓冲（正向跨缓冲累积、反向跨块拼接），不会被截断。
//! - **解析前剔除**：调用方给了 `select` 或跳过快照时，先看行内顶层 `type` / `subtype`
//!   （[`super::format::scan_line_tags`]）预判；被排除的现代行直接丢弃，不做 JSON 解析。
//!   旧格式、分支指针等没有行内修订号的行仍走完整解析，保证修订号与分支判定不变。
//! - **不做重放**：只按落盘顺序输出原始条目；`op` 与压缩边界的视图效果由 `read_events` 的重放负责。
//! - **背压**：生产者在线程池上跑，通过容量为 [`CHANNEL_CAPACITY`] 的有界通道交付批次；消费方丢弃流
//!   时通道关闭，生产者在下一次发送失败后退出。
//! - **修订号**：优先取行内 `revision`；旧文件没有行内修订号时，正向按已解析条数编号，
//!   反向先扫描一遍统计条数（只在检测到旧格式时发生）。
//!
//! 生产者必须运行在 tokio 运行时内（`spawn_blocking`），并在阻塞线程上做文件 IO。

use std::fs::File;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use context_management_contracts::transcript::ReadChunkExt;
use context_management_contracts::transcript::transcript::{
    BoxEntryStream, EntryRecord, EntryType, ReadChunk, ReadDirection, ReadStreamParams, Revision,
    TranscriptError,
};
use core_contracts::SessionId;

use super::format::{
    BranchHead, FORMAT_VERSION, RecordKind, branch_head, entry_type, format_version, parse_record,
    record_kind, scan_line_tags, scan_line_type_prefix,
};

pub(super) const LOG_TARGET: &str = "codeagent_transcript_jsonl";

/// 单次文件读取的字节上限：正向的 `BufReader` 容量、反向的块大小（与整体加载的流式路径一致）。
pub(super) const READ_BUFFER_BYTES: usize = 1024 * 1024;

/// 内部修订号缺失时的哨兵：`parse_record` 原样返回它，用来判断这一行是否带行内修订号。
const MISSING_REVISION: Revision = Revision::MAX;

/// 解析后的流项：成功的一批条目，或一个终止流的中途错误。
type BatchItem = Result<Vec<EntryRecord>, TranscriptError>;

/// 惰性拉取式流：每次 poll 在当前线程同步读取/解析一个批次，不在生产者与消费者之间
/// 跨线程搬运 `Value`（跨线程大量分配/释放会放大 Windows 堆占用）；内存仍只驻留一个读块、
/// 一条待解析行与一个批次。调用方如需避免阻塞异步运行时，应在外层阻塞任务/线程轮询。
pub(super) fn spawn(
    path: PathBuf,
    session_id: SessionId,
    params: ReadStreamParams,
    chunk: ReadChunk,
    reject_branch: bool,
) -> BoxEntryStream<'static> {
    enum State {
        Start {
            path: PathBuf,
            session_id: SessionId,
            params: ReadStreamParams,
            chunk: ReadChunk,
            reject_branch: bool,
        },
        Iter(Box<dyn Iterator<Item = BatchItem> + Send>),
        Done,
    }

    struct LazyStream {
        state: State,
    }

    impl LazyStream {
        fn next_batch(&mut self) -> Option<BatchItem> {
            loop {
                match &mut self.state {
                    State::Start {
                        path,
                        session_id,
                        params,
                        chunk,
                        reject_branch,
                    } => {
                        let path = path.clone();
                        let session_id = session_id.clone();
                        let params = params.clone();
                        let chunk = *chunk;
                        let reject_branch = *reject_branch;
                        self.state = State::Done;
                        let file = match File::open(&path) {
                            Ok(file) => file,
                            Err(error) if error.kind() == ErrorKind::NotFound => return None,
                            Err(error) => return Some(Err(io_error(&session_id, error))),
                        };
                        if super::stream_parallel::eligible(&path, &params, chunk)
                            && let Ok(Some(head)) = probe_head(&path, &session_id)
                            && head.format == Some(FORMAT_VERSION)
                            && !head.legacy
                            && head.branch.is_none()
                        {
                            match super::stream_parallel::ParallelForward::new(
                                path.clone(),
                                session_id.clone(),
                                chunk,
                            ) {
                                Ok(parallel) => {
                                    self.state = State::Iter(Box::new(parallel)
                                        as Box<dyn Iterator<Item = BatchItem> + Send>);
                                    continue;
                                }
                                Err(error) => {
                                    self.state = State::Done;
                                    return Some(Err(error));
                                }
                            }
                        }
                        let plan = StreamPlan::new(params, chunk);
                        let iterator: Box<dyn Iterator<Item = BatchItem> + Send> =
                            match plan.direction {
                                ReadDirection::Forward => {
                                    let reader = BufReader::with_capacity(READ_BUFFER_BYTES, file);
                                    Box::new(ForwardBatches::new(
                                        reader,
                                        path,
                                        session_id,
                                        plan,
                                        reject_branch,
                                    ))
                                }
                                ReadDirection::Backward => {
                                    let len = match file.metadata() {
                                        Ok(metadata) => metadata.len(),
                                        Err(error) => {
                                            return Some(Err(io_error(&session_id, error)));
                                        }
                                    };
                                    match BackwardBatches::new(
                                        file,
                                        len,
                                        path,
                                        session_id,
                                        plan,
                                        reject_branch,
                                    ) {
                                        Ok(batches) => Box::new(batches),
                                        Err(error) => return Some(Err(error)),
                                    }
                                }
                            };
                        self.state = State::Iter(iterator);
                    }
                    State::Iter(iterator) => match iterator.next() {
                        Some(batch) => return Some(batch),
                        None => {
                            self.state = State::Done;
                            return None;
                        }
                    },
                    State::Done => return None,
                }
            }
        }
    }

    Box::pin(futures_util::stream::unfold(
        LazyStream {
            state: State::Start {
                path,
                session_id,
                params,
                chunk,
                reject_branch,
            },
        },
        |mut stream| async move { stream.next_batch().map(|item| (item, stream)) },
    ))
}

/// 逐条判定的流式读取计划：过滤、区间、条数上限与分块。
struct StreamPlan {
    direction: ReadDirection,
    select: Option<Vec<EntryType>>,
    key_values: Option<Vec<(String, serde_json::Value)>>,
    from: Revision,
    to: Option<Revision>,
    limit: Option<u32>,
    skip_snapshots: bool,
    max_entries: Option<usize>,
    max_bytes: Option<usize>,
    batch: Vec<EntryRecord>,
    bytes: usize,
    emitted: u32,
}

impl StreamPlan {
    fn new(params: ReadStreamParams, chunk: ReadChunk) -> Self {
        Self {
            direction: params.direction,
            select: params.select,
            key_values: params.key_values.map(|filter| filter.key_values),
            from: params.range.from,
            to: params.range.to,
            limit: params.limit,
            skip_snapshots: params.skip_file_history_snapshots,
            max_entries: chunk.max_entries(),
            max_bytes: chunk.max_bytes(),
            batch: Vec::new(),
            bytes: 0,
            emitted: 0,
        }
    }

    /// 条目是否通过逐条过滤（类型 / 键值 / 区间 / 跳过快照）。
    fn accepts(&self, record: &EntryRecord) -> bool {
        let selected = self.select.as_ref().is_none_or(|types| {
            entry_type(&record.entry).is_some_and(|kind| types.contains(&kind))
        });
        let keyed = self.key_values.as_ref().is_none_or(|key_values| {
            key_values
                .iter()
                .all(|(key, value)| record.entry.get(key) == Some(value))
        });
        let in_range =
            record.revision >= self.from && self.to.is_none_or(|to| record.revision <= to);
        let snapshot_skipped = self.skip_snapshots
            && entry_type(&record.entry) == Some(EntryType::FileHistorySnapshot);
        selected && keyed && in_range && !snapshot_skipped
    }

    /// 扫描是否已越过区间：正向超过上界 / 反向低于下界时不再读取。
    fn past_range(&self, record: &EntryRecord) -> bool {
        match self.direction {
            ReadDirection::Forward => self.to.is_some_and(|to| record.revision > to),
            ReadDirection::Backward => record.revision < self.from,
        }
    }

    /// 条数上限是否已达到。
    fn limit_reached(&self) -> bool {
        self.limit.is_some_and(|limit| self.emitted >= limit)
    }

    /// 只看行内顶层字段预判：被 `select`（或快照跳过）排除的现代行不必做 JSON 解析。
    ///
    /// 旧格式没有行内修订号，修订号按已解析条数编号：跳过一行会让后续编号错位，因此
    /// 只有带顶层行内修订号的行才走这条捷径；分支指针、旧格式与无法判别的行交给完整解析。
    /// `modern` 为真表示本文件已确认是现代格式（首条可解析记录带行内修订号），此时只需看行首
    /// 的 `type` / `subtype` 就能判定，不必扫完整行。
    fn skips_before_parsing(&self, line: &[u8], modern: bool) -> bool {
        if self.select.is_none() && !self.skip_snapshots {
            return false;
        }
        let entry_type = if modern {
            match scan_line_type_prefix(line) {
                Some(kind) => kind,
                None => {
                    let Some(tags) = scan_line_tags(line) else {
                        return false;
                    };
                    tags.entry_type
                }
            }
        } else {
            let Some(tags) = scan_line_tags(line) else {
                return false;
            };
            if !tags.has_inline_revision {
                return false;
            }
            tags.entry_type
        };
        if self.skip_snapshots && entry_type == Some(EntryType::FileHistorySnapshot) {
            return true;
        }
        self.select
            .as_ref()
            .is_some_and(|types| !entry_type.is_some_and(|kind| types.contains(&kind)))
    }

    /// 收一条已通过过滤的记录；满批时返回该批，由调用方交给消费者。
    fn push(&mut self, record: EntryRecord, bytes: usize) -> Option<Vec<EntryRecord>> {
        self.batch.push(record);
        self.bytes += bytes;
        self.emitted += 1;
        self.full().then(|| self.take())
    }

    /// 扫描结束时交出不满的末批。
    fn flush(&mut self) -> Option<Vec<EntryRecord>> {
        (!self.batch.is_empty()).then(|| self.take())
    }

    fn full(&self) -> bool {
        let by_entries = self
            .max_entries
            .is_some_and(|limit| self.batch.len() >= limit);
        let by_bytes = self.max_bytes.is_some_and(|limit| self.bytes >= limit);
        by_entries || by_bytes
    }

    fn take(&mut self) -> Vec<EntryRecord> {
        self.bytes = 0;
        std::mem::take(&mut self.batch)
    }
}

/// 正向扫描：从文件开头逐行读取。
struct ForwardBatches<R> {
    reader: R,
    path: PathBuf,
    session_id: SessionId,
    plan: StreamPlan,
    reject_branch: bool,
    line: Vec<u8>,
    parsed: Revision,
    branch_pointer: bool,
    first_record_checked: bool,
    /// 文件是否为现代格式（首条非分支记录带行内修订号）：确认后 select 预判只看行首。
    modern: Option<bool>,
    done: bool,
}

impl<R: BufRead> ForwardBatches<R> {
    fn new(
        reader: R,
        path: PathBuf,
        session_id: SessionId,
        plan: StreamPlan,
        reject_branch: bool,
    ) -> Self {
        Self {
            reader,
            path,
            session_id,
            plan,
            reject_branch,
            line: Vec::new(),
            parsed: 0,
            branch_pointer: false,
            first_record_checked: false,
            modern: None,
            done: false,
        }
    }

    /// 读一行放进 `line`：EOF 返回 `Ok(0)`，读到的字节数否则返回；中断重试。
    fn read_line(&mut self) -> io::Result<usize> {
        self.line.clear();
        self.reader.read_until(b'\n', &mut self.line)
    }
}

impl<R: BufRead> Iterator for ForwardBatches<R> {
    type Item = BatchItem;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        loop {
            if self.plan.limit_reached() {
                self.done = true;
                return self.plan.flush().map(Ok);
            }
            let read = match self.read_line() {
                Ok(read) => read,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => {
                    self.done = true;
                    return Some(Err(io_error(&self.session_id, error)));
                }
            };
            if read == 0 {
                self.done = true;
                return self.plan.flush().map(Ok);
            }
            if !self.line.ends_with(b"\n") {
                log_partial_tail(&self.path);
                self.done = true;
                return self.plan.flush().map(Ok);
            }
            let line = strip_line_end(&self.line);
            // 首条可解析记录必须先完整解析（格式版本与分支指针判定），通过后才按顶层类别早退。
            if self.first_record_checked
                && self
                    .plan
                    .skips_before_parsing(line, self.modern == Some(true))
            {
                continue;
            }
            // 分支指针不占修订号：首条是 branch 时，后续无行内修订号的行按记录数减一编号。
            let fallback = if self.branch_pointer && self.parsed > 0 {
                self.parsed - 1
            } else {
                self.parsed
            };
            let Some(record) = parse_record(line, fallback) else {
                continue;
            };
            if self.modern.is_none() && record_kind(&record.entry) != Some(RecordKind::Branch) {
                self.modern =
                    Some(scan_line_tags(line).is_some_and(|tags| tags.has_inline_revision));
            }
            if !self.first_record_checked {
                self.first_record_checked = true;
                let format = format_version(&record.entry);
                if format != Some(FORMAT_VERSION) {
                    self.done = true;
                    return Some(Err(unsupported_format(&self.session_id, format)));
                }
                if record_kind(&record.entry) == Some(RecordKind::Branch) {
                    if self.reject_branch {
                        self.done = true;
                        return Some(Err(branch_not_streamable(&self.session_id)));
                    }
                    self.branch_pointer = true;
                }
            }
            self.parsed += 1;
            if self.plan.past_range(&record) {
                self.done = true;
                return self.plan.flush().map(Ok);
            }
            if !self.plan.accepts(&record) {
                continue;
            }
            if let Some(batch) = self.plan.push(record, line.len()) {
                return Some(Ok(batch));
            }
            if self.plan.limit_reached() {
                self.done = true;
                return self.plan.flush().map(Ok);
            }
        }
    }
}

/// 反向扫描：从文件尾部按块回扫，块内从右往左切行。
struct BackwardBatches<R> {
    reader: R,
    path: PathBuf,
    session_id: SessionId,
    plan: StreamPlan,
    /// 文件左边界处的半行：下一次读到更早的块后拼成完整行。
    carry: Vec<u8>,
    /// `carry` 这一行是否已由后续块里的换行终止：为 `true` 时它不是文件末尾的半行。
    carry_terminated: bool,
    /// 下一次读取的结束位置（不含）。
    position: u64,
    /// 当前窗口右边界是否正好是一行的行尾。
    right_is_line: bool,
    /// 是否还没读过第一块（第一块的右边界是 EOF）。
    first_block: bool,
    /// 旧格式（没有行内修订号）预扫描得到的记录总数；现代文件为 `None`。
    total_records: Option<Revision>,
    /// 文件是否为现代格式（首条记录带行内修订号或是分支指针）：确认后预判只看行首。
    modern: bool,
    /// 已切好、待解析的行（从右往左）。
    lines: std::vec::IntoIter<Vec<u8>>,
    done: bool,
}

impl<R: Read + Seek> BackwardBatches<R> {
    fn new(
        reader: R,
        len: u64,
        path: PathBuf,
        session_id: SessionId,
        plan: StreamPlan,
        reject_branch: bool,
    ) -> Result<Self, TranscriptError> {
        let mut this = Self {
            reader,
            path,
            session_id,
            plan,
            carry: Vec::new(),
            carry_terminated: false,
            position: len,
            right_is_line: false,
            first_block: true,
            total_records: None,
            modern: false,
            lines: Vec::new().into_iter(),
            done: len == 0,
        };
        if len == 0 {
            return Ok(this);
        }
        // 第一块的右边界是 EOF：以 `\n` 结尾时最后一段是空段，否则是待丢弃的半行。
        let mut tail = [0u8; 1];
        this.reader
            .seek(SeekFrom::Start(len - 1))
            .and_then(|_| this.reader.read_exact(&mut tail))
            .map_err(|error| io_error(&this.session_id, error))?;
        this.right_is_line = tail[0] == b'\n';
        // 首行用于格式版本校验与旧格式探测（旧格式没有行内修订号，反向需要先统计条数）。
        let head = {
            let mut buffered = BufReader::new(&mut this.reader);
            probe_first_record(&mut buffered, &this.session_id)?
        };
        let Some(head) = head else {
            return Err(unsupported_format(&this.session_id, None));
        };
        if head.format != Some(FORMAT_VERSION) {
            return Err(unsupported_format(&this.session_id, head.format));
        }
        if head.branch.is_some() && reject_branch {
            return Err(branch_not_streamable(&this.session_id));
        }
        if head.legacy {
            let mut buffered = BufReader::new(&mut this.reader);
            this.total_records = Some(count_records(&mut buffered, &this.session_id)?);
        }
        this.modern = head.branch.is_some() || !head.legacy;
        this.reader
            .seek(SeekFrom::Start(0))
            .map_err(|error| io_error(&this.session_id, error))?;
        Ok(this)
    }

    /// 读下一块（更早的字节）并从右往左切行；文件读完时返回 `false` 且 `lines` 为空。
    fn read_block(&mut self) -> Result<bool, TranscriptError> {
        if self.position == 0 {
            return Ok(false);
        }
        let start = self.position.saturating_sub(READ_BUFFER_BYTES as u64);
        let len = usize::try_from(self.position - start).unwrap_or(READ_BUFFER_BYTES);
        let mut block = vec![0u8; len];
        self.reader
            .seek(SeekFrom::Start(start))
            .and_then(|_| self.reader.read_exact(&mut block))
            .map_err(|error| io_error(&self.session_id, error))?;
        self.position = start;
        block.extend_from_slice(&self.carry);
        self.carry.clear();
        let at_start = self.position == 0;
        let mut lines = Vec::new();
        let segments: Vec<&[u8]> = block.split(|byte| *byte == b'\n').collect();
        let last = segments.len() - 1;
        if segments.len() == 1 {
            // 整块没有换行：要么还在半行里（留作 carry），要么是文件开头剩下的那一行。
            if at_start {
                // 文件开头只剩一行：它在后续块里遇到过换行（carry 被终止）才是完整行；
                // 否则是整份文件没有换行或文件末尾半行，按半行丢弃。
                if self.carry_terminated {
                    lines.push(segments[0].to_vec());
                } else {
                    log_partial_tail(&self.path);
                }
            } else {
                self.carry = segments[0].to_vec();
            }
        } else {
            // 右端段：首块以 EOF 为边界（不以 `\n` 结尾时是待丢弃的半行），其后各块的右端都是行尾。
            let right_complete = !self.first_block || self.right_is_line;
            if right_complete && !segments[last].is_empty() {
                lines.push(segments[last].to_vec());
            }
            self.first_block = false;
            for segment in segments[1..last].iter().rev() {
                lines.push(segment.to_vec());
            }
            if at_start {
                lines.push(segments[0].to_vec());
            } else {
                self.carry = segments[0].to_vec();
                // 这一段由块内更靠后的换行终止：后面的块把它拼完整后是完整行，不是半行。
                self.carry_terminated = true;
            }
        }
        self.lines = lines.into_iter();
        Ok(!self.lines.as_slice().is_empty())
    }
}

impl<R: Read + Seek> Iterator for BackwardBatches<R> {
    type Item = BatchItem;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        loop {
            if self.plan.limit_reached() {
                self.done = true;
                return self.plan.flush().map(Ok);
            }
            if let Some(line) = self.lines.next() {
                if self.plan.skips_before_parsing(&line, self.modern) {
                    continue;
                }
                let Some(mut record) = parse_record(&line, MISSING_REVISION) else {
                    continue;
                };
                if record.revision == MISSING_REVISION {
                    // 没有行内修订号：旧格式按预扫描的总数从右往左编号；现代文件的唯一无号行是分支指针（编号 0）。
                    record.revision = match self.total_records {
                        Some(next) => {
                            let revision = next.saturating_sub(1);
                            self.total_records = Some(revision);
                            revision
                        }
                        None => 0,
                    };
                }
                if self.plan.past_range(&record) {
                    self.done = true;
                    return self.plan.flush().map(Ok);
                }
                if !self.plan.accepts(&record) {
                    continue;
                }
                if let Some(batch) = self.plan.push(record, line.len()) {
                    return Some(Ok(batch));
                }
                if self.plan.limit_reached() {
                    self.done = true;
                    return self.plan.flush().map(Ok);
                }
                continue;
            }
            if self.position == 0 {
                self.done = true;
                return self.plan.flush().map(Ok);
            }
            match self.read_block() {
                Ok(_) => {}
                Err(error) => {
                    self.done = true;
                    return Some(Err(error));
                }
            }
        }
    }
}

/// 文件头部判别：首条可解析记录携带的信息。
pub(super) struct HeadRecord {
    /// 该记录声明的格式版本。
    pub format: Option<u64>,
    /// 是否旧格式：首条记录没有行内修订号且不是分支基线指针（分支指针本来就不带修订号）。
    pub legacy: bool,
    /// 首条记录是分支基线指针时给出。
    pub branch: Option<BranchHead>,
}

/// 打开文件探测首条可解析记录；文件不存在或没有完整可解析行时返回 `Ok(None)`。
pub(super) fn probe_head(
    path: &Path,
    session_id: &SessionId,
) -> Result<Option<HeadRecord>, TranscriptError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error(session_id, error)),
    };
    let mut reader = BufReader::with_capacity(READ_BUFFER_BYTES, file);
    probe_first_record(&mut reader, session_id)
}

/// 读首条可解析记录；空文件或没有完整可解析行时返回 `None`。
fn probe_first_record<R: BufRead + Seek>(
    reader: &mut R,
    session_id: &SessionId,
) -> Result<Option<HeadRecord>, TranscriptError> {
    reader
        .seek(SeekFrom::Start(0))
        .map_err(|error| io_error(session_id, error))?;
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = reader
            .read_until(b'\n', &mut line)
            .map_err(|error| io_error(session_id, error))?;
        if read == 0 {
            return Ok(None);
        }
        if !line.ends_with(b"\n") {
            return Ok(None);
        }
        let Some(record) = parse_record(strip_line_end(&line), MISSING_REVISION) else {
            continue;
        };
        let format = format_version(&record.entry);
        let branch = branch_head(&record.entry);
        let legacy = record.revision == MISSING_REVISION && branch.is_none();
        return Ok(Some(HeadRecord {
            format,
            legacy,
            branch,
        }));
    }
}

/// 统计可解析记录数：只在旧格式（没有行内修订号）的反向读取前调用。
fn count_records<R: BufRead + Seek>(
    reader: &mut R,
    session_id: &SessionId,
) -> Result<Revision, TranscriptError> {
    reader
        .seek(SeekFrom::Start(0))
        .map_err(|error| io_error(session_id, error))?;
    let mut line = Vec::new();
    let mut count = 0;
    loop {
        line.clear();
        let read = reader
            .read_until(b'\n', &mut line)
            .map_err(|error| io_error(session_id, error))?;
        if read == 0 {
            return Ok(count);
        }
        if !line.ends_with(b"\n") {
            return Ok(count);
        }
        if parse_record(strip_line_end(&line), MISSING_REVISION).is_some() {
            count += 1;
        }
    }
}

/// 去掉行尾的 `\n` 与可能的 `\r`。
pub(super) fn strip_line_end(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

pub(super) fn log_partial_tail(path: &Path) {
    agent_telemetry::event!(
        Debug,
        "streaming transcript read stopped at a trailing partial line"
    );
    tracing::debug!(
        target: LOG_TARGET,
        file = %path.display(),
        "streaming transcript read stopped at a trailing partial line"
    );
}

pub(super) fn io_error(session_id: &SessionId, error: io::Error) -> TranscriptError {
    TranscriptError::IoError {
        session_id: session_id.as_str().to_owned(),
        reason: error.to_string(),
    }
}

fn branch_not_streamable(session_id: &SessionId) -> TranscriptError {
    TranscriptError::BackendError {
        session_id: session_id.as_str().to_owned(),
        reason: "streaming branch transcripts is not supported; use read_events".into(),
    }
}

fn unsupported_format(session_id: &SessionId, found: Option<u64>) -> TranscriptError {
    TranscriptError::BackendError {
        session_id: session_id.as_str().to_owned(),
        reason: format!("unsupported transcript format version: {found:?}"),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/transcript_jsonl/stream/tests.rs"]
mod tests;
