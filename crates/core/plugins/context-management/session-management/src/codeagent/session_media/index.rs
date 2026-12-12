//! 每会话的媒体元数据索引。
//!
//! 索引是 `<session-data-dir>/media/index.json`，记录类型、ID、子类型、字节数与时间。读取时
//! 文件可解析就直接使用，不存在或不可解析就从媒体文件重建；重建只依赖文件名与文件元数据，
//! 因此子类型会退化为空，但媒体仍然可读、可列。

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use context_management_contracts::SessionId;
use context_management_contracts::session::session_media::{MediaError, MediaMeta, MediaType};
use serde::{Deserialize, Serialize};

use super::path::{
    make_media_path, media_type_name, parse_media_type, system_time_ms, validate_media_id,
};

/// 媒体目录名。
pub const MEDIA_DIR: &str = "media";

/// 索引文件名。
pub const INDEX_FILE: &str = "index.json";

/// 当前索引版本。
pub const INDEX_VERSION: u32 = 1;

/// 索引文件。
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct IndexFile {
    /// 布局版本。
    #[serde(default)]
    pub version: u32,
    /// 全部条目。
    #[serde(default)]
    pub entries: Vec<IndexEntry>,
}

/// 一条媒体记录。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct IndexEntry {
    /// 媒体类别。
    pub media_type: MediaType,
    /// 媒体 ID。
    pub id: String,
    /// 内容子类型。
    #[serde(default)]
    pub subtype: Option<String>,
    /// 字节数。
    pub size_bytes: u64,
    /// 创建时间（Unix 毫秒）。
    pub created_at_ms: u64,
    /// 最近更新时间（Unix 毫秒）。
    pub updated_at_ms: u64,
}

impl IndexEntry {
    /// 转成对外元信息；路径不合法时返回 `None`。
    pub fn to_meta(&self, session_id: &SessionId) -> Option<MediaMeta> {
        let path = make_media_path(session_id, self.media_type, self.id.as_str()).ok()?;
        Some(MediaMeta {
            path,
            media_type: self.media_type,
            subtype: self.subtype.clone(),
            size_bytes: self.size_bytes,
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
        })
    }
}

impl IndexFile {
    /// 查找一条记录。
    pub fn find(&self, media_type: MediaType, id: &str) -> Option<&IndexEntry> {
        self.entries
            .iter()
            .find(|entry| entry.media_type == media_type && entry.id == id)
    }

    /// 删除一条记录，返回被删除的记录。
    pub fn remove(&mut self, media_type: MediaType, id: &str) -> Option<IndexEntry> {
        let position = self
            .entries
            .iter()
            .position(|entry| entry.media_type == media_type && entry.id == id)?;
        Some(self.entries.remove(position))
    }

    /// 按 `(type, id)` 去重；同键以先出现的记录为准。
    pub fn deduplicate(&mut self) {
        let mut seen = BTreeMap::new();
        self.entries.retain(|entry| {
            seen.insert((media_type_name(entry.media_type), entry.id.clone()), ())
                .is_none()
        });
    }
}

/// 读取索引；文件缺失或不可解析时从媒体目录重建。
pub fn load_index(media_root: &Path, index_file: &Path) -> IndexFile {
    if let Ok(bytes) = fs::read(index_file)
        && let Ok(mut index) = serde_json::from_slice::<IndexFile>(&bytes)
        && index.version == INDEX_VERSION
    {
        index.deduplicate();
        return index;
    }
    rebuild_index(media_root)
}

/// 从媒体目录重建索引。
pub fn rebuild_index(media_root: &Path) -> IndexFile {
    let mut index = IndexFile {
        version: INDEX_VERSION,
        entries: Vec::new(),
    };
    let Ok(entries) = fs::read_dir(media_root) else {
        return index;
    };
    for entry in entries.flatten() {
        let type_dir = entry.path();
        if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            continue;
        }
        let Some(type_name) = type_dir.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Ok(media_type) = parse_media_type(type_name) else {
            continue;
        };
        let Ok(files) = fs::read_dir(&type_dir) else {
            continue;
        };
        for file in files.flatten() {
            if !file.file_type().map(|kind| kind.is_file()).unwrap_or(false) {
                continue;
            }
            let Some(id) = file.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if validate_media_id(&id).is_err() {
                continue;
            }
            let Ok(metadata) = file.metadata() else {
                continue;
            };
            let created_at_ms = system_time_ms(metadata.modified().ok()).max(1_u64);
            index.entries.push(IndexEntry {
                media_type,
                id,
                subtype: None,
                size_bytes: metadata.len(),
                created_at_ms,
                updated_at_ms: created_at_ms,
            });
        }
    }
    index.entries.sort_by(|left, right| {
        left.created_at_ms
            .cmp(&right.created_at_ms)
            .then_with(|| left.id.cmp(&right.id))
    });
    index
}

/// 原子写入索引：先写临时文件，再重命名；目标存在且重命名失败时先删除目标再重试一次。
pub fn write_index(index_file: &Path, index: &IndexFile) -> Result<(), MediaError> {
    if let Some(parent) = index_file.parent() {
        fs::create_dir_all(parent).map_err(io_error)?;
    }
    let payload = serde_json::to_vec_pretty(index)
        .map_err(|error| MediaError::Io(format!("media index serialization failed: {error}")))?;
    let temporary = index_file.with_extension("json.tmp");
    fs::write(&temporary, payload).map_err(io_error)?;
    if fs::rename(&temporary, index_file).is_ok() {
        return Ok(());
    }
    // Windows 不允许重命名覆盖已存在的文件；目标已经写了一半时删掉再重试一次。
    if index_file.exists() {
        fs::remove_file(index_file).map_err(io_error)?;
    }
    fs::rename(&temporary, index_file).map_err(io_error)
}

/// 把 IO 错误转成契约错误；不把本机路径写进错误文本。
fn io_error(error: std::io::Error) -> MediaError {
    MediaError::Io(error.kind().to_string())
}
