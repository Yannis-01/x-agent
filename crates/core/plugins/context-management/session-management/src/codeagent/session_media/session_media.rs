//! `session-media` 的核心：文件即事实的存储、空间策略与会话级缓存。
//!
//! 媒体文件是唯一事实来源：`media/<type>/<subtype>-<uuid>`，文件内容就是原始载荷；没有
//! `index.json`，也不额外写文件头。磁盘操作是同步的，契约的异步方法统一经
//! `spawn_blocking` 执行。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use context_management_contracts::BoxFuture;
use context_management_contracts::SessionId;
use context_management_contracts::session::session_media::{
    MediaCacheControl, MediaError, MediaFilter, MediaMeta, MediaPath, MediaSpaceControl, MediaType,
    MediaUpdate, SessionMediaApi,
};
use context_management_contracts::validate_session_id;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use super::cache::MediaCache;
use super::path::{
    MediaLayout, ParsedMediaPath, make_media_filename, make_media_path, media_type_name,
    normalize_media_subtype, parse_media_filename, parse_media_type, parse_media_uri,
    system_time_ms,
};
use super::space::normalize_space_control;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session_media";

/// 媒体哈希索引表。
const MEDIA_DB_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS media_entries (
    path TEXT PRIMARY KEY NOT NULL,
    file_path TEXT NOT NULL,
    session_id TEXT NOT NULL,
    media_type TEXT NOT NULL,
    subtype TEXT NOT NULL,
    id TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    sha256 BLOB NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS media_entries_dedupe
    ON media_entries (session_id, media_type, subtype, sha256);
";

/// 会话媒体服务实现。
#[derive(Clone)]
pub struct SessionMedia {
    store: Arc<MediaStore>,
}

/// 同步事件发布线程使用弱引用，插件退役后不延长存储的生命周期。
#[derive(Clone, Debug, Default)]
pub struct SessionMediaWriter(Arc<RwLock<std::sync::Weak<MediaStore>>>);

impl SessionMediaWriter {
    pub fn bind(&self, owner: &SessionMedia) {
        *self.0.write().unwrap_or_else(poisoned) = Arc::downgrade(&owner.store);
    }

    pub fn store(
        &self,
        session: &SessionId,
        kind: MediaType,
        subtype: Option<&str>,
        bytes: &[u8],
    ) -> Result<MediaPath, MediaError> {
        let store = self
            .0
            .read()
            .unwrap_or_else(poisoned)
            .upgrade()
            .ok_or(MediaError::NotFound)?;
        store.to_media(session, kind, subtype, bytes)
    }
}

struct MediaStore {
    layout: MediaLayout,
    /// 媒体哈希索引；用于按内容去重，并在删除/淘汰时同步删除条目。
    db: Mutex<Connection>,
    /// 串行化文件写入与删除。
    io: Mutex<()>,
    policies: RwLock<Vec<MediaSpaceControl>>,
    cache: Mutex<MediaCache>,
}

impl SessionMedia {
    /// 以配置根构造组件；媒体根是 `config_home/projects`，哈希索引是 `config_home/media.db`。
    pub fn new(config_home: impl Into<PathBuf>) -> Result<Self, MediaError> {
        let config_home: PathBuf = config_home.into();
        let db_path = config_home.join("media.db");
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent).map_err(io_failure)?;
        }
        let db = Connection::open(&db_path).map_err(db_error)?;
        db.execute_batch(MEDIA_DB_SCHEMA).map_err(db_error)?;
        Ok(Self {
            store: Arc::new(MediaStore {
                layout: MediaLayout::new(config_home),
                db: Mutex::new(db),
                io: Mutex::new(()),
                policies: RwLock::new(Vec::new()),
                cache: Mutex::new(MediaCache::default()),
            }),
        })
    }

    /// 执行一次空间策略，返回被移除的条目数。
    pub fn enforce_space(&self) -> BoxFuture<'_, Result<usize, MediaError>> {
        self.on_disk(MediaStore::enforce_space)
    }

    /// 清空一个会话的缓存；`session/next/closed` 时调用。
    pub fn clear_session_cache(&self, session_id: &SessionId) {
        self.store
            .cache
            .lock()
            .unwrap_or_else(poisoned)
            .clear_session(session_id);
    }

    /// 删除一个会话的媒体目录并清空缓存；`session/next/deleted` 时调用。
    pub fn purge_session_media(
        &self,
        session_id: &SessionId,
    ) -> BoxFuture<'_, Result<bool, MediaError>> {
        let session_id = session_id.clone();
        self.on_disk(move |store| store.purge_session_media(&session_id))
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
                .map_err(|error| MediaError::io(format!("media worker failed: {error}")))?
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

    fn get_media_absolute_path<'a>(
        &'a self,
        session_id: &'a SessionId,
        path: &'a str,
    ) -> BoxFuture<'a, Result<PathBuf, MediaError>> {
        let session_id = session_id.clone();
        let raw = path.to_owned();
        self.on_disk(move |store| {
            let parsed = parse_media_uri(&session_id, &raw)?;
            store.absolute_path(&parsed)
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

    fn lookup_media_by_digest<'a>(
        &'a self,
        session_id: &'a SessionId,
        digest: &'a str,
    ) -> BoxFuture<'a, Result<Option<MediaMeta>, MediaError>> {
        let session_id = session_id.clone();
        let content_hash = parse_sha256_hex(digest);
        self.on_disk(move |store| match content_hash {
            Some(content_hash) => store.lookup_by_digest(&session_id, &content_hash),
            None => Ok(None),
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
    /// 按内容摘要找一条仍然存在的会话媒体；只读，不接管去重逻辑的写入路径。
    ///
    /// 索引里可能有同一摘要的多条登记（不同子类型、不同时间），逐条核对文件是否还在；文件已
    /// 不在时 [`MediaStore::get_media`] 会顺手清掉索引项，这里跳过继续找下一条。
    fn lookup_by_digest(
        &self,
        session_id: &SessionId,
        content_hash: &[u8; 32_usize],
    ) -> Result<Option<MediaMeta>, MediaError> {
        let paths = {
            let db = self.db.lock().unwrap_or_else(poisoned);
            let mut statement = db
                .prepare(
                    "SELECT path FROM media_entries
                     WHERE session_id = ?1 AND sha256 = ?2
                     ORDER BY created_at_ms ASC, path ASC",
                )
                .map_err(db_error)?;
            let rows = statement
                .query_map(
                    params![session_id.as_str(), content_hash.as_slice()],
                    |row| row.get::<_, String>(0),
                )
                .map_err(db_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(db_error)?
        };
        for path in paths {
            let Ok(parsed) = parse_media_uri(session_id, &path) else {
                continue;
            };
            if let Ok(meta) = self.get_media(&parsed) {
                return Ok(Some(meta));
            }
        }
        Ok(None)
    }

    fn absolute_path(&self, path: &ParsedMediaPath) -> Result<PathBuf, MediaError> {
        let session_dir = self.layout.resolve_session_dir(&path.session_id)?;
        let file = self
            .layout
            .media_file(&session_dir, path.media_type, path.id.as_str());
        parse_media_filename(path.id.as_str())?;
        self.check_file(path, &file)?;
        std::path::absolute(&file).map_err(io_failure)
    }

    fn get_media(&self, path: &ParsedMediaPath) -> Result<MediaMeta, MediaError> {
        let session_dir = self.layout.resolve_session_dir(&path.session_id)?;
        let file = self
            .layout
            .media_file(&session_dir, path.media_type, path.id.as_str());
        let metadata = self.check_file(path, &file)?;
        media_meta_from_file(
            &path.session_id,
            path.media_type,
            path.id.as_str(),
            &metadata,
        )
    }

    fn load_media(&self, path: &ParsedMediaPath) -> Result<Vec<u8>, MediaError> {
        let session_dir = self.layout.resolve_session_dir(&path.session_id)?;
        let file = self
            .layout
            .media_file(&session_dir, path.media_type, path.id.as_str());
        let _metadata = self.check_file(path, &file)?;
        let (subtype, _uuid) = parse_media_filename(path.id.as_str())?;
        let payload = fs::read(&file).map_err(io_failure)?;
        self.cache.lock().unwrap_or_else(poisoned).insert(
            path.path.clone(),
            payload.clone(),
            path.session_id.clone(),
            path.media_type,
            subtype,
        );
        Ok(payload)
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
        let type_dir = self.layout.type_dir(&session_dir, media_type);
        fs::create_dir_all(&type_dir).map_err(io_failure)?;
        let guard = self.io.lock().unwrap_or_else(poisoned);
        let content_hash = sha256(bytes);
        if let Some(existing) =
            self.find_duplicate(session_id, media_type, subtype.as_deref(), &content_hash)?
        {
            return Ok(existing);
        }
        let uuid = uuid::Uuid::new_v4().to_string();
        let filename = make_media_filename(subtype.as_deref(), &uuid)?;
        let path = make_media_path(session_id, media_type, &filename)?;
        let file = self.layout.media_file(&session_dir, media_type, &filename);
        fs::write(&file, bytes).map_err(io_failure)?;
        let metadata = fs::metadata(&file).map_err(io_failure)?;
        let (created_at_ms, updated_at_ms) = file_times(&metadata);
        if let Err(error) = self.insert_entry(NewMediaEntry {
            path: path.0.as_str(),
            file_path: &file,
            session_id,
            media_type,
            subtype: subtype.as_deref(),
            id: &filename,
            size_bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            content_hash: &content_hash,
            created_at_ms,
            updated_at_ms,
        }) {
            let _ = fs::remove_file(&file);
            return Err(error);
        }
        drop(guard);
        if let Err(error) = self.enforce_space() {
            agent_telemetry::event!(
                Warn,
                "session_media_space_enforcement_failed",
                session_id = session_id.as_str(),
            );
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
        let file = self
            .layout
            .media_file(&session_dir, path.media_type, path.id.as_str());
        let guard = self.io.lock().unwrap_or_else(poisoned);
        match fs::remove_file(&file) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.cache
                    .lock()
                    .unwrap_or_else(poisoned)
                    .remove(&path.path);
                let _ = self.delete_entry(path.path.0.as_str());
                return Err(MediaError::NotFound);
            }
            Err(error) => return Err(io_failure(error)),
        }
        drop(guard);
        self.cache
            .lock()
            .unwrap_or_else(poisoned)
            .remove(&path.path);
        self.delete_entry(path.path.0.as_str())?;
        self.cleanup_empty_dirs(&session_dir, path.media_type);
        Ok(())
    }

    fn update_media(
        &self,
        path: &ParsedMediaPath,
        update: &MediaUpdate,
    ) -> Result<MediaMeta, MediaError> {
        let session_dir = self.layout.resolve_session_dir(&path.session_id)?;
        let old_file = self
            .layout
            .media_file(&session_dir, path.media_type, path.id.as_str());
        let old_metadata = self.check_file(path, &old_file)?;
        let (old_subtype, uuid) = parse_media_filename(path.id.as_str())?;
        let subtype = match &update.subtype {
            Some(subtype) => normalize_media_subtype(Some(subtype.as_str()))?,
            None => old_subtype,
        };
        let payload = match &update.bytes {
            Some(bytes) => bytes.clone(),
            None => fs::read(&old_file).map_err(io_failure)?,
        };
        let content_hash = sha256(&payload);
        let (created_at_ms, _) = file_times(&old_metadata);
        let filename = make_media_filename(subtype.as_deref(), &uuid)?;
        let new_path = make_media_path(&path.session_id, path.media_type, &filename)?;
        let guard = self.io.lock().unwrap_or_else(poisoned);
        let new_file = self
            .layout
            .media_file(&session_dir, path.media_type, &filename);
        fs::write(&new_file, &payload).map_err(io_failure)?;
        if new_path != path.path {
            if let Err(error) = fs::remove_file(&old_file)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                return Err(io_failure(error));
            }
            self.cleanup_empty_dirs(&session_dir, path.media_type);
        }
        let metadata = fs::metadata(&new_file).map_err(io_failure)?;
        let (_, updated_at_ms) = file_times(&metadata);
        if new_path != path.path {
            self.delete_entry(path.path.0.as_str())?;
        }
        self.insert_entry(NewMediaEntry {
            path: new_path.0.as_str(),
            file_path: &new_file,
            session_id: &path.session_id,
            media_type: path.media_type,
            subtype: subtype.as_deref(),
            id: &filename,
            size_bytes: u64::try_from(payload.len()).unwrap_or(u64::MAX),
            content_hash: &content_hash,
            created_at_ms,
            updated_at_ms: updated_at_ms.max(created_at_ms),
        })?;
        drop(guard);
        self.cache
            .lock()
            .unwrap_or_else(poisoned)
            .remove(&path.path);
        self.cache.lock().unwrap_or_else(poisoned).remove(&new_path);
        if let Err(error) = self.enforce_space() {
            agent_telemetry::event!(
                Warn,
                "session_media_space_enforcement_failed",
                session_id = path.session_id.as_str(),
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = path.session_id.as_str(),
                media_type = media_type_name(path.media_type),
                error_kind = ?error,
                "session_media_space_enforcement_failed"
            );
        }
        Ok(MediaMeta {
            path: new_path,
            media_type: path.media_type,
            subtype,
            size_bytes: u64::try_from(payload.len()).unwrap_or(u64::MAX),
            created_at_ms,
            updated_at_ms: updated_at_ms.max(created_at_ms),
        })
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
            self.collect_session_media(&session_dir, &sid, filter, &mut metas);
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

    fn collect_session_media(
        &self,
        session_dir: &Path,
        session_id: &SessionId,
        filter: &MediaFilter,
        metas: &mut Vec<MediaMeta>,
    ) {
        let media_root = self.layout.media_root(session_dir);
        let Ok(types) = fs::read_dir(&media_root) else {
            return;
        };
        for type_entry in types.flatten() {
            if !type_entry
                .file_type()
                .map(|kind| kind.is_dir())
                .unwrap_or(false)
            {
                continue;
            }
            let Some(type_name) = type_entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let Ok(media_type) = parse_media_type(&type_name) else {
                continue;
            };
            let Ok(files) = fs::read_dir(type_entry.path()) else {
                continue;
            };
            for file in files.flatten() {
                if !file.file_type().map(|kind| kind.is_file()).unwrap_or(false) {
                    continue;
                }
                let Some(filename) = file.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                let Ok(metadata) = file.metadata() else {
                    continue;
                };
                let Ok(meta) = media_meta_from_file(session_id, media_type, &filename, &metadata)
                else {
                    continue;
                };
                if filter_matches(filter, &meta) {
                    metas.push(meta);
                }
            }
        }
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
        let guard = self.io.lock().unwrap_or_else(poisoned);
        self.prune_missing_entries()?;
        let policies = self.policies.read().unwrap_or_else(poisoned).clone();
        if policies.is_empty() {
            drop(guard);
            return Ok(0_usize);
        }
        let mut entries = self.scan_media();
        let mut removed = 0_usize;
        let now = super::path::now_ms();
        for policy in &policies {
            let mut matched: Vec<usize> = entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| {
                    entry.media_type == policy.media_type
                        && (policy.subtype.is_none()
                            || entry.subtype.as_deref() == policy.subtype.as_deref())
                })
                .map(|(index, _)| index)
                .collect();
            matched.sort_by(|left, right| {
                entries[*left]
                    .created_at_ms
                    .cmp(&entries[*right].created_at_ms)
                    .then_with(|| entries[*left].path.cmp(&entries[*right].path))
            });
            let mut doomed: Vec<usize> = Vec::new();
            let mut remaining: Vec<usize> = Vec::new();
            for index in matched {
                let expired = policy.max_age.is_some_and(|age| {
                    let age_ms = u64::try_from(age.as_millis()).unwrap_or(u64::MAX);
                    now.saturating_sub(entries[index].created_at_ms) > age_ms
                });
                if expired {
                    doomed.push(index);
                } else {
                    remaining.push(index);
                }
            }
            let mut count = u64::try_from(remaining.len()).unwrap_or(u64::MAX);
            let mut total_bytes = remaining.iter().fold(0_u64, |total, index| {
                total.saturating_add(entries[*index].size_bytes)
            });
            let mut position = 0_usize;
            while (policy.max_entries.is_some_and(|max| count > max)
                || policy.max_bytes.is_some_and(|max| total_bytes > max))
                && position < remaining.len()
            {
                let index = remaining[position];
                doomed.push(index);
                count = count.saturating_sub(1_u64);
                total_bytes = total_bytes.saturating_sub(entries[index].size_bytes);
                position = position.saturating_add(1);
            }
            for index in &doomed {
                let entry = &entries[*index];
                match fs::remove_file(&entry.file) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(io_failure(error)),
                }
                self.cache
                    .lock()
                    .unwrap_or_else(poisoned)
                    .remove(&entry.path);
                self.delete_entry(&entry.path.0)?;
                removed = removed.saturating_add(1);
            }
            doomed.sort_unstable();
            for index in doomed.into_iter().rev() {
                entries.remove(index);
            }
        }
        drop(guard);
        Ok(removed)
    }

    fn scan_media(&self) -> Vec<MatchedEntry> {
        let mut entries = Vec::new();
        for session_dir in self.layout.session_dirs() {
            let Some(session_id) = session_dir
                .file_name()
                .and_then(|name| name.to_str())
                .map(SessionId::new)
            else {
                continue;
            };
            let media_root = self.layout.media_root(&session_dir);
            let Ok(types) = fs::read_dir(&media_root) else {
                continue;
            };
            for type_entry in types.flatten() {
                if !type_entry
                    .file_type()
                    .map(|kind| kind.is_dir())
                    .unwrap_or(false)
                {
                    continue;
                }
                let Some(type_name) = type_entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                let Ok(media_type) = parse_media_type(&type_name) else {
                    continue;
                };
                let Ok(files) = fs::read_dir(type_entry.path()) else {
                    continue;
                };
                for file in files.flatten() {
                    if !file.file_type().map(|kind| kind.is_file()).unwrap_or(false) {
                        continue;
                    }
                    let Some(filename) = file.file_name().to_str().map(str::to_owned) else {
                        continue;
                    };
                    let Ok(metadata) = file.metadata() else {
                        continue;
                    };
                    let Ok(meta) =
                        media_meta_from_file(&session_id, media_type, &filename, &metadata)
                    else {
                        continue;
                    };
                    entries.push(MatchedEntry {
                        file: file.path(),
                        path: meta.path,
                        media_type,
                        subtype: meta.subtype,
                        created_at_ms: meta.created_at_ms,
                        size_bytes: meta.size_bytes,
                    });
                }
            }
        }
        entries
    }

    fn find_duplicate(
        &self,
        session_id: &SessionId,
        media_type: MediaType,
        subtype: Option<&str>,
        content_hash: &[u8; 32],
    ) -> Result<Option<MediaPath>, MediaError> {
        let subtype_key = subtype.unwrap_or("");
        loop {
            let row: Option<(String, String, i64, String)> = {
                let db = self.db.lock().unwrap_or_else(poisoned);
                let mut statement = db
                    .prepare(
                        "SELECT id, path, size_bytes, file_path FROM media_entries
                         WHERE session_id = ?1 AND media_type = ?2 AND subtype = ?3 AND sha256 = ?4
                         ORDER BY created_at_ms ASC LIMIT 1",
                    )
                    .map_err(db_error)?;
                statement
                    .query_row(
                        params![
                            session_id.as_str(),
                            media_type_name(media_type),
                            subtype_key,
                            content_hash.as_slice()
                        ],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                    )
                    .optional()
                    .map_err(db_error)?
            };
            let Some((_id, path, size_bytes, file_path)) = row else {
                return Ok(None);
            };
            let file = PathBuf::from(file_path);
            let matches = fs::metadata(&file).ok().is_some_and(|metadata| {
                metadata.is_file() && i64::try_from(metadata.len()).ok() == Some(size_bytes)
            });
            if matches {
                return Ok(Some(MediaPath(path)));
            }
            self.delete_entry(&path)?;
        }
    }

    fn purge_session_media(&self, session_id: &SessionId) -> Result<bool, MediaError> {
        let session_dir = match self.layout.resolve_session_dir(session_id) {
            Ok(session_dir) => session_dir,
            Err(MediaError::NotFound) => {
                self.cache
                    .lock()
                    .unwrap_or_else(poisoned)
                    .clear_session(session_id);
                self.delete_session_entries(session_id)?;
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        let media_root = self.layout.media_root(&session_dir);
        let removed = match fs::remove_dir_all(&media_root) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(io_failure(error)),
        };
        self.cache
            .lock()
            .unwrap_or_else(poisoned)
            .clear_session(session_id);
        self.delete_session_entries(session_id)?;
        Ok(removed)
    }

    fn cleanup_empty_dirs(&self, session_dir: &Path, media_type: MediaType) {
        let type_dir = self.layout.type_dir(session_dir, media_type);
        let _ = fs::remove_dir(&type_dir);
        let _ = fs::remove_dir(self.layout.media_root(session_dir));
    }

    fn insert_entry(&self, entry: NewMediaEntry<'_>) -> Result<(), MediaError> {
        let db = self.db.lock().unwrap_or_else(poisoned);
        db.execute(
            "INSERT OR REPLACE INTO media_entries
                (path, file_path, session_id, media_type, subtype, id, size_bytes, sha256, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                entry.path,
                entry.file_path.to_string_lossy().into_owned(),
                entry.session_id.as_str(),
                media_type_name(entry.media_type),
                entry.subtype.unwrap_or(""),
                entry.id,
                i64::try_from(entry.size_bytes).unwrap_or(i64::MAX),
                entry.content_hash.as_slice(),
                i64::try_from(entry.created_at_ms).unwrap_or(i64::MAX),
                i64::try_from(entry.updated_at_ms).unwrap_or(i64::MAX),
            ],
        )
        .map_err(db_error)?;
        Ok(())
    }

    fn delete_entry(&self, path: &str) -> Result<(), MediaError> {
        let db = self.db.lock().unwrap_or_else(poisoned);
        db.execute("DELETE FROM media_entries WHERE path = ?1", params![path])
            .map_err(db_error)?;
        Ok(())
    }

    fn delete_session_entries(&self, session_id: &SessionId) -> Result<(), MediaError> {
        let db = self.db.lock().unwrap_or_else(poisoned);
        db.execute(
            "DELETE FROM media_entries WHERE session_id = ?1",
            params![session_id.as_str()],
        )
        .map_err(db_error)?;
        Ok(())
    }

    fn prune_missing_entries(&self) -> Result<(), MediaError> {
        let rows: Vec<(String, String)> = {
            let db = self.db.lock().unwrap_or_else(poisoned);
            let mut statement = db
                .prepare("SELECT path, file_path FROM media_entries")
                .map_err(db_error)?;
            let rows = statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(db_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(db_error)?
        };
        for (path, file_path) in rows {
            if !Path::new(&file_path).is_file() {
                self.delete_entry(&path)?;
            }
        }
        Ok(())
    }

    fn check_file(&self, path: &ParsedMediaPath, file: &Path) -> Result<fs::Metadata, MediaError> {
        let metadata = match fs::metadata(file) {
            Ok(metadata) => metadata,
            Err(error) => {
                self.cache
                    .lock()
                    .unwrap_or_else(poisoned)
                    .remove(&path.path);
                let _ = self.delete_entry(path.path.0.as_str());
                return Err(io_failure(error));
            }
        };
        if metadata.is_file() {
            Ok(metadata)
        } else {
            self.cache
                .lock()
                .unwrap_or_else(poisoned)
                .remove(&path.path);
            let _ = self.delete_entry(path.path.0.as_str());
            Err(MediaError::NotFound)
        }
    }
}

/// 空间策略执行时收集到的一条候选。
struct MatchedEntry {
    file: PathBuf,
    path: MediaPath,
    media_type: MediaType,
    subtype: Option<String>,
    created_at_ms: u64,
    size_bytes: u64,
}

/// 写入哈希索引的一条记录。
struct NewMediaEntry<'a> {
    path: &'a str,
    file_path: &'a Path,
    session_id: &'a SessionId,
    media_type: MediaType,
    subtype: Option<&'a str>,
    id: &'a str,
    size_bytes: u64,
    content_hash: &'a [u8; 32],
    created_at_ms: u64,
    updated_at_ms: u64,
}

/// 从文件名和文件系统元数据构造元信息。
fn media_meta_from_file(
    session_id: &SessionId,
    media_type: MediaType,
    filename: &str,
    metadata: &fs::Metadata,
) -> Result<MediaMeta, MediaError> {
    let (subtype, _uuid) = parse_media_filename(filename)?;
    let path = make_media_path(session_id, media_type, filename)?;
    let (created_at_ms, updated_at_ms) = file_times(metadata);
    Ok(MediaMeta {
        path,
        media_type,
        subtype,
        size_bytes: metadata.len(),
        created_at_ms,
        updated_at_ms,
    })
}

/// 创建/更新时间；创建时间不可用时回退到修改时间。
fn file_times(metadata: &fs::Metadata) -> (u64, u64) {
    let updated = system_time_ms(metadata.modified().ok()).max(1_u64);
    let created = system_time_ms(metadata.created().ok());
    let created = if created == 0 { updated } else { created };
    (created, updated.max(created))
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

/// 把 64 位十六进制摘要解码成 32 字节；长度或字符不合法时返回 `None`。
fn parse_sha256_hex(digest: &str) -> Option<[u8; 32_usize]> {
    let bytes = digest.as_bytes();
    if bytes.len() != 64_usize {
        return None;
    }
    let mut decoded = [0_u8; 32_usize];
    for (index, slot) in decoded.iter_mut().enumerate() {
        let pair = &bytes[index * 2_usize..index * 2_usize + 2_usize];
        *slot = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16_u32).ok()?;
    }
    Some(decoded)
}

/// 把 IO 错误转成契约错误；只保留错误类别，不带本机路径。
fn io_failure(error: std::io::Error) -> MediaError {
    if error.kind() == std::io::ErrorKind::NotFound {
        MediaError::NotFound
    } else {
        // 原始 errno 一并带出去：落盘回执按码归因，不再从文本里猜类别。
        MediaError::io_from(&error)
    }
}

/// 计算载荷 SHA-256。
fn sha256(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize().into()
}

/// 把 SQLite 错误转成契约错误。
fn db_error(error: rusqlite::Error) -> MediaError {
    // 数据库错误没有 OS errno，保留文本供归因回退。
    MediaError::io(format!("media database: {error}"))
}

/// 锁中毒时取回内部值：媒体存储没有跨调用不变量，继续工作比 panic 更合适。
fn poisoned<T>(poisoned: std::sync::PoisonError<T>) -> T {
    poisoned.into_inner()
}
