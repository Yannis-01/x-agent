//! `session-media` 的核心：落盘、索引、空间策略与内存缓存。
//!
//! 磁盘操作是同步的；契约的异步方法统一经 `spawn_blocking` 执行，避免阻塞运行时。
//! 索引写入与文件删除在同一个进程锁内完成；读取依赖索引的原子替换，不需要拿写锁。

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use context_management_contracts::BoxFuture;
use context_management_contracts::SessionId;
use context_management_contracts::session::session_media::{
    MediaCacheControl, MediaError, MediaFilter, MediaMeta, MediaPath, MediaSpaceControl, MediaType,
    MediaUpdate, SessionMediaApi,
};
use context_management_contracts::validate_session_id;

use super::cache::MediaCache;
use super::index::{INDEX_VERSION, IndexEntry, IndexFile, load_index, write_index};
use super::path::{
    MediaLayout, ParsedMediaPath, make_media_path, media_type_name, normalize_media_subtype,
    now_ms, parse_media_uri, system_time_ms, validate_media_id,
};
use super::space::normalize_space_control;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session_media";

/// 会话媒体服务实现。
#[derive(Clone)]
pub struct SessionMedia {
    store: Arc<MediaStore>,
}

struct MediaStore {
    layout: MediaLayout,
    /// 串行化索引读改写与文件写入。
    io: Mutex<()>,
    policies: RwLock<Vec<MediaSpaceControl>>,
    cache: Mutex<MediaCache>,
}

impl SessionMedia {
    /// 以配置根构造组件；媒体根是 `config_home/projects`。
    pub fn new(config_home: impl Into<PathBuf>) -> Self {
        Self {
            store: Arc::new(MediaStore {
                layout: MediaLayout::new(config_home),
                io: Mutex::new(()),
                policies: RwLock::new(Vec::new()),
                cache: Mutex::new(MediaCache::default()),
            }),
        }
    }

    /// 执行一次空间策略，返回被移除的条目数。
    pub fn enforce_space(&self) -> BoxFuture<'_, Result<usize, MediaError>> {
        self.on_disk(MediaStore::enforce_space)
    }

    /// 在阻塞线程池里执行一次磁盘操作。
    fn on_disk<T, F>(&self, operation: F) -> BoxFuture<'_, Result<T, MediaError>>
    where
        T: Send + 'static,
        F: FnOnce(&MediaStore) -> Result<T, MediaError> + Send + 'static,
    {
        let store = Arc::clone(&self.store);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || operation(&store))
                .await
                .map_err(|error| MediaError::Io(format!("media worker failed: {error}")))?
        })
    }
}

impl SessionMediaApi for SessionMedia {
    fn get_media<'a>(
        &'a self,
        session_id: &'a SessionId,
        path: &'a str,
    ) -> BoxFuture<'a, Result<MediaMeta, MediaError>> {
        let session_id = session_id.clone();
        let raw = path.to_owned();
        self.on_disk(move |store| {
            let parsed = parse_media_uri(&session_id, &raw)?;
            store.get_media(&parsed)
        })
    }

    fn load_media<'a>(
        &'a self,
        session_id: &'a SessionId,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u8>, MediaError>> {
        let session_id = session_id.clone();
        let raw = path.to_owned();
        self.on_disk(move |store| {
            let parsed = parse_media_uri(&session_id, &raw)?;
            store.load_media(&parsed)
        })
    }

    fn load_media_with_cache<'a>(
        &'a self,
        session_id: &'a SessionId,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u8>, MediaError>> {
        let session_id = session_id.clone();
        let raw = path.to_owned();
        self.on_disk(move |store| {
            let parsed = parse_media_uri(&session_id, &raw)?;
            store.load_media_with_cache(&parsed.path)
        })
    }

    fn to_media<'a>(
        &'a self,
        session_id: &'a SessionId,
        media_type: MediaType,
        subtype: Option<&'a str>,
        bytes: &'a [u8],
    ) -> BoxFuture<'a, Result<MediaPath, MediaError>> {
        let session_id = session_id.clone();
        let subtype = subtype.map(str::to_owned);
        let bytes = bytes.to_vec();
        self.on_disk(move |store| {
            store.to_media(&session_id, media_type, subtype.as_deref(), &bytes)
        })
    }

    fn delete_media<'a>(
        &'a self,
        session_id: &'a SessionId,
        path: &'a str,
    ) -> BoxFuture<'a, Result<(), MediaError>> {
        let session_id = session_id.clone();
        let raw = path.to_owned();
        self.on_disk(move |store| {
            let parsed = parse_media_uri(&session_id, &raw)?;
            store.delete_media(&parsed)
        })
    }

    fn list_media<'a>(
        &'a self,
        session_id: Option<&'a SessionId>,
        filter: &'a MediaFilter,
    ) -> BoxFuture<'a, Result<Vec<MediaMeta>, MediaError>> {
        let session_id = session_id.cloned();
        let filter = filter.clone();
        self.on_disk(move |store| store.list_media(session_id.as_ref(), &filter))
    }

    fn update_media<'a>(
        &'a self,
        session_id: &'a SessionId,
        path: &'a str,
        update: &'a MediaUpdate,
    ) -> BoxFuture<'a, Result<MediaMeta, MediaError>> {
        let session_id = session_id.clone();
        let raw = path.to_owned();
        let update = update.clone();
        self.on_disk(move |store| {
            let parsed = parse_media_uri(&session_id, &raw)?;
            store.update_media(&parsed, &update)
        })
    }

    fn register_media_space_control<'a>(
        &'a self,
        control: MediaSpaceControl,
    ) -> BoxFuture<'a, Result<(), MediaError>> {
        self.on_disk(move |store| store.register_media_space_control(control))
    }

    fn register_media_cache_control<'a>(
        &'a self,
        control: MediaCacheControl,
    ) -> BoxFuture<'a, Result<(), MediaError>> {
        self.on_disk(move |store| store.register_media_cache_control(control))
    }
}

impl MediaStore {
    fn get_media(&self, path: &ParsedMediaPath) -> Result<MediaMeta, MediaError> {
        let session_dir = self.layout.resolve_session_dir(&path.session_id)?;
        let media_root = self.layout.media_root(&session_dir);
        let index = load_index(&media_root, &self.layout.index_file(&session_dir));
        if let Some(meta) = index
            .find(path.media_type, path.id.as_str())
            .and_then(|entry| entry.to_meta(&path.session_id))
        {
            return Ok(meta);
        }
        let file = self
            .layout
            .media_file(&session_dir, path.media_type, path.id.as_str());
        let metadata = fs::metadata(&file).map_err(io_failure)?;
        if !metadata.is_file() {
            return Err(MediaError::NotFound);
        }
        let time = system_time_ms(metadata.modified().ok()).max(1_u64);
        Ok(MediaMeta {
            path: path.path.clone(),
            media_type: path.media_type,
            subtype: None,
            size_bytes: metadata.len(),
            created_at_ms: time,
            updated_at_ms: time,
        })
    }

    fn load_media(&self, path: &ParsedMediaPath) -> Result<Vec<u8>, MediaError> {
        let session_dir = self.layout.resolve_session_dir(&path.session_id)?;
        let media_root = self.layout.media_root(&session_dir);
        let index = load_index(&media_root, &self.layout.index_file(&session_dir));
        let subtype = index
            .find(path.media_type, path.id.as_str())
            .and_then(|entry| entry.subtype.clone());
        let file = self
            .layout
            .media_file(&session_dir, path.media_type, path.id.as_str());
        let bytes = fs::read(&file).map_err(io_failure)?;
        self.cache.lock().unwrap_or_else(poisoned).insert(
            path.path.clone(),
            bytes.clone(),
            path.media_type,
            subtype,
        );
        Ok(bytes)
    }

    fn load_media_with_cache(&self, path: &MediaPath) -> Result<Vec<u8>, MediaError> {
        self.cache
            .lock()
            .unwrap_or_else(poisoned)
            .get(path)
            .ok_or(MediaError::CacheMiss)
    }

    fn to_media(
        &self,
        session_id: &SessionId,
        media_type: MediaType,
        subtype: Option<&str>,
        bytes: &[u8],
    ) -> Result<MediaPath, MediaError> {
        validate_session_id(session_id).map_err(|_| MediaError::InvalidSessionId)?;
        let subtype = normalize_media_subtype(subtype)?;
        let session_dir = self.layout.resolve_session_dir(session_id)?;
        let guard = self.io.lock().unwrap_or_else(poisoned);
        let media_root = self.layout.media_root(&session_dir);
        fs::create_dir_all(&media_root).map_err(io_failure)?;
        let type_dir = media_root.join(media_type_name(media_type));
        fs::create_dir_all(&type_dir).map_err(io_failure)?;
        let index_file = self.layout.index_file(&session_dir);
        let mut index = load_index(&media_root, &index_file);
        index.version = INDEX_VERSION;
        let id = generate_id(media_type, &type_dir, &index)?;
        let file = type_dir.join(&id);
        fs::write(&file, bytes).map_err(io_failure)?;
        let now = now_ms().max(1_u64);
        index.entries.push(IndexEntry {
            media_type,
            id: id.clone(),
            subtype: subtype.clone(),
            size_bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            created_at_ms: now,
            updated_at_ms: now,
        });
        write_index(&index_file, &index)?;
        drop(guard);
        let path = make_media_path(session_id, media_type, id)?;
        // 空间策略失败不回滚已经写入的媒体：数据已经落盘，下一次写入或后台任务会重试。
        if let Err(error) = self.enforce_space() {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                media_type = media_type_name(media_type),
                error_kind = ?error,
                "session_media_space_enforcement_failed"
            );
        }
        Ok(path)
    }

    fn delete_media(&self, path: &ParsedMediaPath) -> Result<(), MediaError> {
        let session_dir = self.layout.resolve_session_dir(&path.session_id)?;
        let guard = self.io.lock().unwrap_or_else(poisoned);
        let media_root = self.layout.media_root(&session_dir);
        let index_file = self.layout.index_file(&session_dir);
        let mut index = load_index(&media_root, &index_file);
        let removed = index.remove(path.media_type, path.id.as_str());
        let file = self
            .layout
            .media_file(&session_dir, path.media_type, path.id.as_str());
        let file_removed = match fs::remove_file(&file) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(io_failure(error)),
        };
        if removed.is_none() && !file_removed {
            return Err(MediaError::NotFound);
        }
        write_index(&index_file, &index)?;
        drop(guard);
        self.cache
            .lock()
            .unwrap_or_else(poisoned)
            .remove(&path.path);
        Ok(())
    }

    fn update_media(
        &self,
        path: &ParsedMediaPath,
        update: &MediaUpdate,
    ) -> Result<MediaMeta, MediaError> {
        let session_dir = self.layout.resolve_session_dir(&path.session_id)?;
        let normalized_subtype = match &update.subtype {
            Some(subtype) => Some(normalize_media_subtype(Some(subtype.as_str()))?),
            None => None,
        };
        let guard = self.io.lock().unwrap_or_else(poisoned);
        let media_root = self.layout.media_root(&session_dir);
        let index_file = self.layout.index_file(&session_dir);
        let mut index = load_index(&media_root, &index_file);
        let entry = index
            .entries
            .iter_mut()
            .find(|entry| entry.media_type == path.media_type && entry.id == path.id)
            .ok_or(MediaError::NotFound)?;
        let mut changed = false;
        if let Some(bytes) = &update.bytes {
            let type_dir = media_root.join(media_type_name(path.media_type));
            fs::create_dir_all(&type_dir).map_err(io_failure)?;
            fs::write(type_dir.join(path.id.as_str()), bytes).map_err(io_failure)?;
            entry.size_bytes = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
            entry.updated_at_ms = now_ms().max(entry.created_at_ms);
            changed = true;
        }
        if let Some(subtype) = normalized_subtype {
            entry.subtype = subtype;
            entry.updated_at_ms = now_ms().max(entry.created_at_ms);
            changed = true;
        }
        let meta = entry
            .to_meta(&path.session_id)
            .ok_or_else(|| MediaError::Io("media entry is invalid".to_owned()))?;
        if changed {
            write_index(&index_file, &index)?;
        }
        drop(guard);
        if changed {
            self.cache
                .lock()
                .unwrap_or_else(poisoned)
                .remove(&path.path);
            if let Err(error) = self.enforce_space() {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = path.session_id.as_str(),
                    media_type = media_type_name(path.media_type),
                    error_kind = ?error,
                    "session_media_space_enforcement_failed"
                );
            }
        }
        Ok(meta)
    }

    fn list_media(
        &self,
        session_id: Option<&SessionId>,
        filter: &MediaFilter,
    ) -> Result<Vec<MediaMeta>, MediaError> {
        let session_dirs = match session_id {
            Some(session_id) => vec![self.layout.resolve_session_dir(session_id)?],
            None => self.layout.session_dirs(),
        };
        let mut metas = Vec::new();
        for session_dir in session_dirs {
            let Some(sid) = session_dir
                .file_name()
                .and_then(|name| name.to_str())
                .map(SessionId::new)
            else {
                continue;
            };
            let media_root = self.layout.media_root(&session_dir);
            let index = load_index(&media_root, &self.layout.index_file(&session_dir));
            for entry in &index.entries {
                if let Some(meta) = entry.to_meta(&sid)
                    && filter_matches(filter, &meta)
                {
                    metas.push(meta);
                }
            }
        }
        metas.sort_by(|left, right| {
            right
                .created_at_ms
                .cmp(&left.created_at_ms)
                .then_with(|| left.path.cmp(&right.path))
        });
        if let Some(limit) = filter.limit {
            metas.truncate(limit);
        }
        Ok(metas)
    }

    fn register_media_space_control(&self, control: MediaSpaceControl) -> Result<(), MediaError> {
        let control = normalize_space_control(control)?;
        {
            let mut policies = self.policies.write().unwrap_or_else(poisoned);
            policies.retain(|existing| {
                !(existing.media_type == control.media_type && existing.subtype == control.subtype)
            });
            policies.push(control);
        }
        self.enforce_space().map(|_removed| ())
    }

    fn register_media_cache_control(&self, control: MediaCacheControl) -> Result<(), MediaError> {
        self.cache.lock().unwrap_or_else(poisoned).register(control)
    }

    fn enforce_space(&self) -> Result<usize, MediaError> {
        let policies = self.policies.read().unwrap_or_else(poisoned).clone();
        if policies.is_empty() {
            return Ok(0_usize);
        }
        let guard = self.io.lock().unwrap_or_else(poisoned);
        let mut indexes: HashMap<PathBuf, IndexFile> = HashMap::new();
        for session_dir in self.layout.session_dirs() {
            let media_root = self.layout.media_root(&session_dir);
            let index = load_index(&media_root, &self.layout.index_file(&session_dir));
            indexes.insert(session_dir, index);
        }
        let mut dirty: HashSet<PathBuf> = HashSet::new();
        let mut removed_paths: Vec<MediaPath> = Vec::new();
        let now = now_ms();
        for policy in &policies {
            let mut matches: Vec<MatchedEntry> = Vec::new();
            for (session_dir, index) in &indexes {
                let Some(sid) = session_dir
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(SessionId::new)
                else {
                    continue;
                };
                for entry in &index.entries {
                    if entry.media_type != policy.media_type {
                        continue;
                    }
                    if let Some(subtype) = &policy.subtype
                        && entry.subtype.as_deref() != Some(subtype.as_str())
                    {
                        continue;
                    }
                    matches.push(MatchedEntry {
                        session_dir: session_dir.clone(),
                        session_id: sid.clone(),
                        media_type: entry.media_type,
                        id: entry.id.clone(),
                        created_at_ms: entry.created_at_ms,
                        size_bytes: entry.size_bytes,
                    });
                }
            }
            matches.sort_by(|left, right| {
                left.created_at_ms
                    .cmp(&right.created_at_ms)
                    .then_with(|| {
                        media_type_name(left.media_type).cmp(media_type_name(right.media_type))
                    })
                    .then_with(|| left.id.cmp(&right.id))
            });
            let mut doomed: Vec<MatchedEntry> = Vec::new();
            let mut remaining: VecDeque<MatchedEntry> = VecDeque::new();
            for entry in matches {
                let expired = policy.max_age.is_some_and(|age| {
                    let age_ms = u64::try_from(age.as_millis()).unwrap_or(u64::MAX);
                    now.saturating_sub(entry.created_at_ms) > age_ms
                });
                if expired {
                    doomed.push(entry);
                } else {
                    remaining.push_back(entry);
                }
            }
            let mut count = u64::try_from(remaining.len()).unwrap_or(u64::MAX);
            let mut total_bytes = remaining
                .iter()
                .fold(0_u64, |total, entry| total.saturating_add(entry.size_bytes));
            loop {
                let over_entries = policy.max_entries.is_some_and(|max| count > max);
                let over_bytes = policy.max_bytes.is_some_and(|max| total_bytes > max);
                if !over_entries && !over_bytes {
                    break;
                }
                let Some(oldest) = remaining.pop_front() else {
                    break;
                };
                count = count.saturating_sub(1_u64);
                total_bytes = total_bytes.saturating_sub(oldest.size_bytes);
                doomed.push(oldest);
            }
            for entry in doomed {
                let file =
                    self.layout
                        .media_file(&entry.session_dir, entry.media_type, entry.id.as_str());
                match fs::remove_file(&file) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(io_failure(error)),
                }
                if let Some(index) = indexes.get_mut(&entry.session_dir) {
                    index.remove(entry.media_type, entry.id.as_str());
                }
                dirty.insert(entry.session_dir);
                if let Ok(path) = make_media_path(&entry.session_id, entry.media_type, entry.id) {
                    removed_paths.push(path);
                }
            }
        }
        for session_dir in dirty {
            let Some(index) = indexes.get(&session_dir) else {
                continue;
            };
            write_index(&self.layout.index_file(&session_dir), index)?;
        }
        drop(guard);
        let mut cache = self.cache.lock().unwrap_or_else(poisoned);
        for path in &removed_paths {
            cache.remove(path);
        }
        Ok(removed_paths.len())
    }
}

/// 策略执行时收集到的一条候选。
struct MatchedEntry {
    session_dir: PathBuf,
    session_id: SessionId,
    media_type: MediaType,
    id: String,
    created_at_ms: u64,
    size_bytes: u64,
}

/// 生成一个不与现有文件或索引冲突的媒体 ID。
fn generate_id(
    media_type: MediaType,
    type_dir: &std::path::Path,
    index: &IndexFile,
) -> Result<String, MediaError> {
    for _ in 0..4_u8 {
        let id = uuid::Uuid::new_v4().to_string();
        if validate_media_id(&id).is_err() {
            continue;
        }
        if !type_dir.join(&id).exists() && index.find(media_type, &id).is_none() {
            return Ok(id);
        }
    }
    Err(MediaError::Io(
        "could not allocate a unique media id".to_owned(),
    ))
}

/// 把 IO 错误转成契约错误；只保留错误类别，不带本机路径。
fn io_failure(error: std::io::Error) -> MediaError {
    if error.kind() == std::io::ErrorKind::NotFound {
        MediaError::NotFound
    } else {
        MediaError::Io(error.kind().to_string())
    }
}

/// 判断一条元信息是否满足全部过滤条件。
fn filter_matches(filter: &MediaFilter, meta: &MediaMeta) -> bool {
    if filter
        .media_type
        .is_some_and(|media_type| media_type != meta.media_type)
    {
        return false;
    }
    if let Some(subtype) = &filter.subtype
        && meta.subtype.as_deref() != Some(subtype.as_str())
    {
        return false;
    }
    if filter
        .created_after_ms
        .is_some_and(|after| meta.created_at_ms < after)
    {
        return false;
    }
    if filter
        .created_before_ms
        .is_some_and(|before| meta.created_at_ms > before)
    {
        return false;
    }
    if filter
        .min_size_bytes
        .is_some_and(|minimum| meta.size_bytes < minimum)
    {
        return false;
    }
    if filter
        .max_size_bytes
        .is_some_and(|maximum| meta.size_bytes > maximum)
    {
        return false;
    }
    true
}

/// 锁中毒时取回内部值：媒体存储没有跨调用不变量，继续工作比 panic 更合适。
fn poisoned<T>(poisoned: std::sync::PoisonError<T>) -> T {
    poisoned.into_inner()
}
