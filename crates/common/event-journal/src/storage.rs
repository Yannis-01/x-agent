use super::{EventPage, EventView, JournalError, JournalOptions, JournalRecord};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use time::OffsetDateTime;

const MAX_RECORD_BYTES: usize = 2 * 1024 * 1024;
const COMMIT: &[u8; 8] = b"SSECOM01";
const HEADER_BYTES: u64 = 36;

type RecordLocations = Vec<(PathBuf, u64)>;
type ReadPlan = (RecordLocations, u64, u64);

#[derive(Serialize, Deserialize)]
struct Manifest {
    version: u32,
    identity: String,
    floor: u64,
    retry_floor: i64,
}

/// Compact record metadata. Segment paths, publication keys, and workspace
/// membership live in their owning maps so each journal record does not clone
/// those values into the per-record index.
struct Entry {
    segment: u32,
    offset: u64,
    bytes: u32,
}

struct Segment {
    path: PathBuf,
    bytes: u64,
    last: u64,
    first_at: Option<i64>,
    last_issued_at: i64,
}

pub(super) struct Storage {
    options: JournalOptions,
    manifest: Manifest,
    _ownership: File,
    writer: File,
    segments: Vec<Segment>,
    entries: VecDeque<Entry>,
    workspaces: HashMap<String, Vec<u64>>,
    global_envelopes: Vec<u64>,
    publications: HashMap<String, u64>,
    position: u64,
    failed: bool,
}

impl Storage {
    pub(super) fn open(options: JournalOptions) -> Result<Self, JournalError> {
        if options.retention.is_zero()
            || options.max_bytes < 1024
            || options.segment_bytes == 0
            || options.max_records == 0
            || options.segment_bytes > options.max_bytes
        {
            return Err(JournalError::InvalidPublication);
        }
        fs::create_dir_all(&options.directory)?;
        let ownership = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(options.directory.join("writer.lock"))?;
        ownership.try_lock().map_err(std::io::Error::other)?;
        let manifest_path = options.directory.join("manifest.json");
        let manifest = if manifest_path.exists() {
            let manifest: Manifest = serde_json::from_slice(&fs::read(&manifest_path)?)
                .map_err(|_| JournalError::Corrupt)?;
            if manifest.version != 1
                || manifest.identity.len() != 32
                || !manifest
                    .identity
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit())
            {
                return Err(JournalError::Corrupt);
            }
            manifest
        } else {
            if fs::read_dir(&options.directory)?
                .filter_map(Result::ok)
                .any(|entry| {
                    entry
                        .path()
                        .extension()
                        .is_some_and(|extension| extension == "events")
                })
            {
                return Err(JournalError::Corrupt);
            }
            let mut random = [0; 16];
            getrandom::fill(&mut random).map_err(std::io::Error::other)?;
            let manifest = Manifest {
                version: 1,
                identity: random.iter().map(|byte| format!("{byte:02x}")).collect(),
                floor: 0,
                retry_floor: 0,
            };
            save_manifest(&options.directory, &manifest)?;
            manifest
        };
        let mut paths = fs::read_dir(&options.directory)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()?;
        paths.retain(|path| {
            path.extension()
                .is_some_and(|extension| extension == "events")
        });
        paths.sort();
        if paths.is_empty() {
            paths.push(create_segment(&options.directory, manifest.floor + 1)?);
        }
        let writer = OpenOptions::new()
            .read(true)
            .write(true)
            .open(paths.last().ok_or(JournalError::Corrupt)?)?;
        let mut storage = Self {
            position: manifest.floor,
            options,
            manifest,
            _ownership: ownership,
            writer,
            segments: Vec::new(),
            entries: VecDeque::new(),
            workspaces: HashMap::new(),
            global_envelopes: Vec::new(),
            publications: HashMap::new(),
            failed: false,
        };
        for (index, path) in paths.iter().enumerate() {
            storage.recover(path, index + 1 == paths.len())?;
        }
        storage.writer.seek(SeekFrom::End(0))?;
        storage.prune(0)?;
        Ok(storage)
    }

    pub(super) fn identity(&self) -> &str {
        &self.manifest.identity
    }
    pub(super) fn position(&self) -> u64 {
        self.position
    }

    fn recover(&mut self, path: &Path, tail: bool) -> Result<(), JournalError> {
        let mut file = OpenOptions::new().read(true).write(tail).open(path)?;
        let length = file.metadata()?.len();
        let segment_index =
            u32::try_from(self.segments.len()).map_err(|_| JournalError::Corrupt)?;
        self.segments.push(Segment {
            path: path.to_owned(),
            bytes: 0,
            last: self.manifest.floor,
            first_at: None,
            last_issued_at: 0,
        });
        let mut offset = 0;
        let mut first_at = None;
        let mut last_issued_at = 0;
        let mut last = self.manifest.floor;
        while offset < length {
            match read_record(&mut file, offset) {
                Ok((record, bytes)) => {
                    if record.event.id != format!("{}:{}", self.identity(), record.event.sequence) {
                        return Err(JournalError::Corrupt);
                    }
                    if record.event.sequence > self.manifest.floor {
                        if record.event.sequence != self.position + 1 {
                            return Err(JournalError::Corrupt);
                        }
                        self.position = record.event.sequence;
                        self.index(&record, segment_index, offset, bytes)?;
                    }
                    first_at.get_or_insert(record.recorded_at);
                    last_issued_at = last_issued_at.max(record.issued_at);
                    last = record.event.sequence;
                    offset += bytes;
                }
                Err(JournalError::Io(error))
                    if tail && error.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    file.set_len(offset)?;
                    file.sync_all()?;
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        let segment = self.segments.last_mut().ok_or(JournalError::Corrupt)?;
        segment.bytes = offset;
        segment.last = last;
        segment.first_at = first_at;
        segment.last_issued_at = last_issued_at;
        Ok(())
    }

    fn index(
        &mut self,
        record: &JournalRecord,
        segment: u32,
        offset: u64,
        bytes: u64,
    ) -> Result<(), JournalError> {
        let sequence = record.event.sequence;
        if self
            .publications
            .insert(record.publication_key.clone(), sequence)
            .is_some()
        {
            return Err(JournalError::Corrupt);
        }
        if let Some(workspace) = &record.workspace {
            self.workspaces
                .entry(workspace.clone())
                .or_default()
                .push(sequence);
        }
        // 「全局发」的进程级事实（带发布方信封并落了标记）对每个工作区视图可见。
        // 旧式进程记录（信封由账本合成、无标记）保持只进全局流，读侧行为不变。
        if record.workspace.is_none() && record.global_delivery {
            self.global_envelopes.push(sequence);
        }
        let expected = usize::try_from(sequence - self.manifest.floor - 1)
            .map_err(|_| JournalError::Corrupt)?;
        if expected != self.entries.len() {
            return Err(JournalError::Corrupt);
        }
        self.entries.push_back(Entry {
            segment,
            offset,
            bytes: u32::try_from(bytes).map_err(|_| JournalError::Corrupt)?,
        });
        Ok(())
    }

    pub(super) fn check_retry_window(&mut self, issued_at: i64) -> Result<(), JournalError> {
        self.prune(0)?;
        let now = OffsetDateTime::now_utc().unix_timestamp_nanos() as i64;
        let retention = self.options.retention.as_nanos().min(i64::MAX as u128) as i64;
        if issued_at > now.saturating_add(60_000_000_000)
            || issued_at < now.saturating_sub(retention)
            || issued_at <= self.manifest.retry_floor
        {
            return Err(JournalError::PublicationExpired);
        }
        Ok(())
    }

    pub(super) fn publication(&self, key: &str) -> Result<Option<JournalRecord>, JournalError> {
        self.publications
            .get(key)
            .map(|position| self.load(*position))
            .transpose()
    }

    /// 按序追加一批记录：先统一校验和序列化，再逐条写入，最后只刷一次盘。
    ///
    /// 批内任意一条校验失败时整批都不写入；写入中途的 IO 错误会污染写入器，
    /// 之后的追加全部失败（与单条追加的既有语义一致）。
    pub(super) fn append(&mut self, records: &[JournalRecord]) -> Result<(), JournalError> {
        if self.failed {
            return Err(JournalError::Io(std::io::Error::other(
                "journal writer failed",
            )));
        }
        let mut frames = Vec::with_capacity(records.len());
        for record in records {
            let bytes =
                serde_json::to_vec(record).map_err(|_| JournalError::InvalidPublication)?;
            let frame_bytes = HEADER_BYTES + bytes.len() as u64 + COMMIT.len() as u64;
            if bytes.len() > MAX_RECORD_BYTES || frame_bytes > self.options.max_bytes {
                return Err(JournalError::InvalidPublication);
            }
            frames.push((bytes, frame_bytes));
        }
        for (record, (bytes, frame_bytes)) in records.iter().zip(frames) {
            let active = self.segments.last().ok_or(JournalError::Corrupt)?;
            let rotate = active.bytes != 0
                && (active.bytes + frame_bytes > self.options.segment_bytes
                    || self.entries.len() >= self.options.max_records);
            let prepared = (|| {
                if rotate {
                    self.rotate()?;
                }
                self.prune(frame_bytes)
            })();
            if let Err(error) = prepared {
                self.failed = true;
                return Err(error);
            }
            if record.issued_at <= self.manifest.retry_floor {
                return Err(JournalError::PublicationExpired);
            }
            let active = self.segments.last_mut().ok_or(JournalError::Corrupt)?;
            let offset = active.bytes;
            let written = (|| -> std::io::Result<()> {
                self.writer.write_all(&(bytes.len() as u32).to_le_bytes())?;
                self.writer.write_all(&Sha256::digest(&bytes))?;
                self.writer.write_all(&bytes)?;
                self.writer.write_all(COMMIT)
            })();
            if let Err(error) = written {
                self.failed = true;
                return Err(error.into());
            }
            active.bytes += frame_bytes;
            active.last = record.event.sequence;
            active.first_at.get_or_insert(record.recorded_at);
            active.last_issued_at = active.last_issued_at.max(record.issued_at);
            let segment = u32::try_from(
                self.segments
                    .len()
                    .checked_sub(1)
                    .ok_or(JournalError::Corrupt)?,
            )
            .map_err(|_| JournalError::Corrupt)?;
            self.position = record.event.sequence;
            self.index(record, segment, offset, frame_bytes)?;
        }
        if !records.is_empty() {
            // 整批共用一次 fsync：顺序写入多个帧后只确认一次持久化边界。
            if let Err(error) = self.writer.sync_all() {
                self.failed = true;
                return Err(error.into());
            }
        }
        Ok(())
    }

    fn rotate(&mut self) -> Result<(), JournalError> {
        let path = create_segment(&self.options.directory, self.position + 1)?;
        self.writer = OpenOptions::new().read(true).write(true).open(&path)?;
        self.segments.push(Segment {
            path,
            bytes: 0,
            last: self.position,
            first_at: None,
            last_issued_at: 0,
        });
        Ok(())
    }

    fn prune(&mut self, incoming: u64) -> Result<(), JournalError> {
        if self.failed {
            return Err(JournalError::Io(std::io::Error::other(
                "journal writer failed",
            )));
        }
        let oldest = OffsetDateTime::now_utc()
            .unix_timestamp()
            .saturating_sub(self.options.retention.as_secs() as i64);
        if self
            .segments
            .last()
            .and_then(|segment| segment.first_at)
            .is_some_and(|at| at < oldest)
        {
            self.rotate()?;
        }
        let mut total: u64 = self.segments.iter().map(|segment| segment.bytes).sum();
        while self.segments.len() > 1
            && (total.saturating_add(incoming) > self.options.max_bytes
                || self
                    .entries
                    .len()
                    .saturating_add(usize::from(incoming != 0))
                    > self.options.max_records
                || self.segments[0].first_at.is_none_or(|at| at < oldest))
        {
            let old_floor = self.manifest.floor;
            self.manifest.floor = self.manifest.floor.max(self.segments[0].last);
            self.manifest.retry_floor = self
                .manifest
                .retry_floor
                .max(self.segments[0].last_issued_at);
            if let Err(error) = save_manifest(&self.options.directory, &self.manifest) {
                self.failed = true;
                return Err(error);
            }
            let segment = self.segments.remove(0);
            total -= segment.bytes;
            if let Err(error) =
                fs::remove_file(&segment.path).and_then(|_| sync_directory(&self.options.directory))
            {
                self.failed = true;
                return Err(error.into());
            }
            let floor = self.manifest.floor;
            let removed = usize::try_from(floor - old_floor).map_err(|_| JournalError::Corrupt)?;
            if removed > self.entries.len() {
                return Err(JournalError::Corrupt);
            }
            self.entries.drain(..removed);
            self.publications.retain(|_, position| *position > floor);
            for workspace_entries in self.workspaces.values_mut() {
                let start = workspace_entries.partition_point(|&position| position <= floor);
                workspace_entries.drain(..start);
            }
            self.workspaces.retain(|_, positions| !positions.is_empty());
            let start = self
                .global_envelopes
                .partition_point(|&position| position <= floor);
            self.global_envelopes.drain(..start);
        }
        Ok(())
    }

    pub(super) fn check_position(&mut self, position: u64) -> Result<(), JournalError> {
        self.prune(0)?;
        if position < self.manifest.floor {
            return Err(JournalError::HistoryExpired);
        }
        if position > self.position {
            return Err(JournalError::CursorMismatch);
        }
        Ok(())
    }

    pub(super) fn read_plan(
        &mut self,
        view: &EventView,
        after: u64,
        limit: usize,
        max_bytes: u64,
    ) -> Result<ReadPlan, JournalError> {
        self.check_position(after)?;
        let candidates: Vec<_> = match &view.workspace {
            Some(workspace) => {
                // 工作区视图 = 本工作区的记录 + 全局发的信封进程记录，按序号合并。
                let workspace_positions = self
                    .workspaces
                    .get(workspace)
                    .map(|positions| positions.as_slice())
                    .unwrap_or_default();
                let mut merged: Vec<u64> = workspace_positions
                    .iter()
                    .copied()
                    .chain(self.global_envelopes.iter().copied())
                    .collect();
                merged.sort_unstable();
                let start = merged.partition_point(|&position| position <= after);
                merged.into_iter().skip(start).take(limit + 1).collect()
            }
            None => {
                let start = usize::try_from(after - self.manifest.floor)
                    .map_err(|_| JournalError::Corrupt)?;
                let first = self.manifest.floor + 1;
                self.entries
                    .iter()
                    .skip(start)
                    .take(limit + 1)
                    .enumerate()
                    .map(|(offset, _)| first + start as u64 + offset as u64)
                    .collect()
            }
        };
        let mut positions = Vec::new();
        let mut bytes = 0;
        let mut more = false;
        for position in candidates {
            if positions.len() == limit || bytes >= 1024 * 1024 {
                more = true;
                break;
            }
            let index = usize::try_from(position - self.manifest.floor - 1)
                .map_err(|_| JournalError::Corrupt)?;
            bytes += u64::from(self.entries.get(index).ok_or(JournalError::Corrupt)?.bytes);
            if bytes > max_bytes {
                if positions.is_empty() {
                    return Err(JournalError::Io(io::Error::new(
                        io::ErrorKind::FileTooLarge,
                        "event exceeds subscriber page budget",
                    )));
                }
                more = true;
                break;
            }
            positions.push(position);
        }
        let position = if more {
            *positions.last().ok_or(JournalError::Corrupt)?
        } else {
            self.position
        };
        let records = positions
            .into_iter()
            .map(|position| {
                let entry = self
                    .entries
                    .get(
                        usize::try_from(position - self.manifest.floor - 1)
                            .map_err(|_| JournalError::Corrupt)?,
                    )
                    .ok_or(JournalError::HistoryExpired)?;
                let path = self
                    .segments
                    .get(usize::try_from(entry.segment).map_err(|_| JournalError::Corrupt)?)
                    .ok_or(JournalError::HistoryExpired)?
                    .path
                    .clone();
                Ok((path, entry.offset))
            })
            .collect::<Result<Vec<_>, JournalError>>()?;
        Ok((records, position, self.position))
    }

    fn load(&self, position: u64) -> Result<JournalRecord, JournalError> {
        let index = usize::try_from(position - self.manifest.floor - 1)
            .map_err(|_| JournalError::Corrupt)?;
        let entry = self
            .entries
            .get(index)
            .ok_or(JournalError::HistoryExpired)?;
        let path = self
            .segments
            .get(usize::try_from(entry.segment).map_err(|_| JournalError::Corrupt)?)
            .ok_or(JournalError::HistoryExpired)?
            .path
            .clone();
        Ok(read_record(&mut File::open(path)?, entry.offset)?.0)
    }
}

pub(super) fn read_page(
    records: Vec<(PathBuf, u64)>,
    position: u64,
    high_watermark: u64,
) -> Result<EventPage, JournalError> {
    let records = records
        .into_iter()
        .map(|(path, offset)| {
            let mut file = File::open(path).map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    JournalError::HistoryExpired
                } else {
                    JournalError::Io(error)
                }
            })?;
            Ok(read_record(&mut file, offset)?.0)
        })
        .collect::<Result<Vec<_>, JournalError>>()?;
    Ok(EventPage {
        records,
        position,
        high_watermark,
    })
}

fn read_record(file: &mut File, offset: u64) -> Result<(JournalRecord, u64), JournalError> {
    file.seek(SeekFrom::Start(offset))?;
    let mut header = [0; HEADER_BYTES as usize];
    file.read_exact(&mut header)?;
    let length =
        u32::from_le_bytes(header[..4].try_into().map_err(|_| JournalError::Corrupt)?) as usize;
    if length == 0 || length > MAX_RECORD_BYTES {
        return Err(JournalError::Corrupt);
    }
    let mut bytes = vec![0; length];
    file.read_exact(&mut bytes)?;
    let mut commit = [0; 8];
    file.read_exact(&mut commit)?;
    if commit != *COMMIT || Sha256::digest(&bytes)[..] != header[4..] {
        return Err(JournalError::Corrupt);
    }
    let record = serde_json::from_slice(&bytes).map_err(|_| JournalError::Corrupt)?;
    Ok((record, HEADER_BYTES + length as u64 + COMMIT.len() as u64))
}

fn create_segment(directory: &Path, start: u64) -> Result<PathBuf, JournalError> {
    let path = directory.join(format!("{start:020}.events"));
    if path.exists() {
        return Err(JournalError::Corrupt);
    }
    let temporary = directory.join(format!("{start:020}.creating"));
    OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&temporary)?
        .sync_all()?;
    durable_rename(&temporary, &path)?;
    sync_directory(directory)?;
    Ok(path)
}

fn save_manifest(directory: &Path, manifest: &Manifest) -> Result<(), JournalError> {
    let temporary = directory.join("manifest.pending");
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&temporary)?;
    file.write_all(&serde_json::to_vec(manifest).map_err(|_| JournalError::Corrupt)?)?;
    file.sync_all()?;
    drop(file);
    durable_rename(&temporary, &directory.join("manifest.json"))?;
    sync_directory(directory)?;
    Ok(())
}

fn sync_directory(directory: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        File::open(directory)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = directory;
        Ok(())
    }
}

fn durable_rename(source: &Path, destination: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        };
        let source: Vec<_> = source.as_os_str().encode_wide().chain(Some(0)).collect();
        let destination: Vec<_> = destination
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        if unsafe {
            MoveFileExW(
                source.as_ptr(),
                destination.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        fs::rename(source, destination)
    }
}
