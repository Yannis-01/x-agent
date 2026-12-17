//! 媒体路径、文件名、会话数据目录与布局。
//!
//! 媒体文件是 `<session-data-dir>/media/<type>/<subtype>-<uuid>`。会话数据目录沿用转录
//! 后端的布局：`{config_home}/projects/{sanitized cwd}/{sid}/`；只有转录时回退到转录所在
//! 项目下的会话目录。媒体文件内容就是原始载荷，本模块只做路径与标识校验。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use context_management_contracts::SessionId;
use context_management_contracts::session::session_media::{
    MEDIA_ID_MAX_LENGTH, MEDIA_SUBTYPE_MAX_LENGTH, MediaError, MediaPath, MediaType,
};
use context_management_contracts::validate_session_id;

use crate::codeagent::transcript_jsonl::TRANSCRIPT_SUFFIX;

/// 媒体目录名。
pub const MEDIA_DIR: &str = "media";

/// 媒体 URI 的 scheme。
pub const MEDIA_URI_SCHEME: &str = "session-media";

/// 媒体 URI 的规范前缀。
pub const MEDIA_URI_PREFIX: &str = "session-media://";

/// 没有子类型时文件名使用的占位符。
pub const UNKNOWN_SUBTYPE: &str = "unknown";

/// 全部媒体类别。
pub const MEDIA_TYPES: [MediaType; 5] = [
    MediaType::Image,
    MediaType::Video,
    MediaType::Audio,
    MediaType::Plain,
    MediaType::Application,
];

/// 媒体类别在路径中使用的名称。
pub const fn media_type_name(media_type: MediaType) -> &'static str {
    match media_type {
        MediaType::Image => "image",
        MediaType::Video => "video",
        MediaType::Audio => "audio",
        MediaType::Plain => "plain",
        MediaType::Application => "application",
    }
}

/// 按名称解析媒体类别；大小写不敏感。
pub fn parse_media_type(value: &str) -> Result<MediaType, MediaError> {
    MEDIA_TYPES
        .into_iter()
        .find(|media_type| media_type_name(*media_type).eq_ignore_ascii_case(value))
        .ok_or_else(|| MediaError::InvalidType(value.to_owned()))
}

/// 校验媒体 ID（即文件名）：`[A-Za-z0-9._+-]`，长度 1～128。
pub fn validate_media_id(id: &str) -> Result<(), MediaError> {
    let valid = !id.is_empty()
        && id.len() <= MEDIA_ID_MAX_LENGTH
        && id != "."
        && id != ".."
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'+' | b'-'));
    if valid {
        Ok(())
    } else {
        Err(MediaError::InvalidId(id.to_owned()))
    }
}

/// 规范化并校验子类型：去掉首尾空白，空值表示没有子类型；`-` 是文件名分隔符，不允许。
pub fn normalize_media_subtype(subtype: Option<&str>) -> Result<Option<String>, MediaError> {
    let Some(subtype) = subtype else {
        return Ok(None);
    };
    let subtype = subtype.trim();
    if subtype.is_empty() {
        return Ok(None);
    }
    let valid = subtype.len() <= MEDIA_SUBTYPE_MAX_LENGTH
        && subtype
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'+'));
    if valid {
        Ok(Some(subtype.to_owned()))
    } else {
        Err(MediaError::InvalidSubtype(subtype.to_owned()))
    }
}

/// 校验 UUID 为规范的小写 36 字符形式。
pub fn validate_uuid(uuid: &str) -> Result<(), MediaError> {
    let parsed = uuid::Uuid::parse_str(uuid)
        .map_err(|_| MediaError::Corrupted(format!("invalid media uuid: {uuid}")))?;
    if parsed.to_string() == uuid {
        Ok(())
    } else {
        Err(MediaError::Corrupted(format!(
            "non-canonical media uuid: {uuid}"
        )))
    }
}

/// 构造文件名 `<subtype>-<uuid>`；没有子类型时使用 `unknown`。
pub fn make_media_filename(subtype: Option<&str>, uuid: &str) -> Result<String, MediaError> {
    let subtype = normalize_media_subtype(subtype)?;
    validate_uuid(uuid)?;
    Ok(format!(
        "{}-{uuid}",
        subtype.as_deref().unwrap_or(UNKNOWN_SUBTYPE)
    ))
}

/// 解析文件名；返回 `(子类型, uuid)`，`unknown` 映射为 `None`。
pub fn parse_media_filename(filename: &str) -> Result<(Option<String>, String), MediaError> {
    validate_media_id(filename)?;
    let (subtype, uuid) = filename
        .split_once('-')
        .ok_or_else(|| MediaError::Corrupted(format!("invalid media filename: {filename}")))?;
    validate_uuid(uuid)?;
    let subtype = if subtype == UNKNOWN_SUBTYPE {
        None
    } else {
        normalize_media_subtype(Some(subtype))?
    };
    Ok((subtype, uuid.to_owned()))
}

/// 解析后的媒体 URI。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParsedMediaPath {
    /// 完整的字符串 URI。
    pub path: MediaPath,
    /// 路径中的会话 ID。
    pub session_id: SessionId,
    /// 媒体类别。
    pub media_type: MediaType,
    /// 媒体 ID（文件名）。
    pub id: String,
}

/// 构造 `session-media://<sid>/<type>/<id>`。
pub fn make_media_path(
    session_id: &SessionId,
    media_type: MediaType,
    id: impl Into<String>,
) -> Result<MediaPath, MediaError> {
    validate_session(session_id)?;
    let id = id.into();
    validate_media_id(&id)?;
    Ok(MediaPath(format!(
        "{MEDIA_URI_PREFIX}{}/{}/{}",
        session_id.as_str(),
        media_type_name(media_type),
        id
    )))
}

/// 解析接口传入的媒体 URI。
///
/// - `session-media://<sid>/<type>/<id>`：完整 URI，原样使用；
/// - `session-media:///<type>/<id>`：省略 `sid`，用 `session_id` 补齐；
/// - 兼容旧格式 `//<sid>/<type>/<id>` 与 `///<type>/<id>`，但输出始终是新 URI。
pub fn parse_media_uri(session_id: &SessionId, raw: &str) -> Result<ParsedMediaPath, MediaError> {
    let raw = raw.trim();
    let (rest, omitted_session) = if let Some(rest) = raw.strip_prefix(MEDIA_URI_PREFIX) {
        match rest.strip_prefix('/') {
            Some(rest) => (rest, true),
            None => (rest, false),
        }
    } else if let Some(rest) = raw.strip_prefix("///") {
        (rest, true)
    } else if let Some(rest) = raw.strip_prefix("//") {
        (rest, false)
    } else {
        return Err(MediaError::InvalidPath(raw.to_owned()));
    };
    let mut segments = rest.split('/');
    let (session_segment, type_segment, id_segment) = if omitted_session {
        let type_segment = segments
            .next()
            .ok_or_else(|| MediaError::InvalidPath(raw.to_owned()))?;
        let id_segment = segments
            .next()
            .ok_or_else(|| MediaError::InvalidPath(raw.to_owned()))?;
        (None, type_segment, id_segment)
    } else {
        let session_segment = segments
            .next()
            .ok_or_else(|| MediaError::InvalidPath(raw.to_owned()))?;
        let type_segment = segments
            .next()
            .ok_or_else(|| MediaError::InvalidPath(raw.to_owned()))?;
        let id_segment = segments
            .next()
            .ok_or_else(|| MediaError::InvalidPath(raw.to_owned()))?;
        (Some(session_segment), type_segment, id_segment)
    };
    if segments.next().is_some() || type_segment.is_empty() || id_segment.is_empty() {
        return Err(MediaError::InvalidPath(raw.to_owned()));
    }
    let session_id = match session_segment {
        Some(session_segment) if !session_segment.is_empty() => SessionId::new(session_segment),
        _ => session_id.clone(),
    };
    validate_session(&session_id)?;
    let media_type = parse_media_type(type_segment)?;
    validate_media_id(id_segment)?;
    let id = id_segment.to_owned();
    let canonical = format!(
        "{MEDIA_URI_PREFIX}{}/{}/{}",
        session_id.as_str(),
        media_type_name(media_type),
        id
    );
    Ok(ParsedMediaPath {
        path: MediaPath(canonical),
        session_id,
        media_type,
        id,
    })
}

/// 校验会话 ID 为 UUID 形状。
fn validate_session(session_id: &SessionId) -> Result<(), MediaError> {
    validate_session_id(session_id).map_err(|_| MediaError::InvalidSessionId)
}

/// 媒体落盘布局。
#[derive(Clone, Debug)]
pub struct MediaLayout {
    projects_root: PathBuf,
}

impl MediaLayout {
    /// `projects_root = config_home/projects`；只做路径运算，不创建目录。
    pub fn new(config_home: impl Into<PathBuf>) -> Self {
        Self {
            projects_root: config_home.into().join("projects"),
        }
    }

    /// 所有项目目录的根。
    pub fn projects_root(&self) -> &Path {
        &self.projects_root
    }

    /// 解析会话的数据目录。已有目录优先；只有转录时返回转录所在项目下的会话目录。
    pub fn resolve_session_dir(&self, session_id: &SessionId) -> Result<PathBuf, MediaError> {
        validate_session_id(session_id).map_err(|_| MediaError::InvalidSessionId)?;
        let entries = fs::read_dir(&self.projects_root).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                MediaError::NotFound
            } else {
                MediaError::Io(error.to_string())
            }
        })?;
        let mut candidates: Vec<(Option<SystemTime>, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let project_dir = entry.path();
            if !project_dir.is_dir() {
                continue;
            }
            let session_dir = project_dir.join(session_id.as_str());
            if session_dir.is_dir() {
                candidates.push((modified_time(&session_dir), session_dir));
                continue;
            }
            let transcript =
                project_dir.join(format!("{}{TRANSCRIPT_SUFFIX}", session_id.as_str()));
            if transcript.is_file() {
                candidates.push((modified_time(&transcript), session_dir));
            }
        }
        candidates
            .into_iter()
            .max_by(|(left_time, left_path), (right_time, right_path)| {
                left_time
                    .cmp(right_time)
                    .then_with(|| left_path.cmp(right_path))
            })
            .map(|(_, path)| path)
            .ok_or(MediaError::NotFound)
    }

    /// 全部已有媒体目录的会话目录，按路径排序。
    pub fn session_dirs(&self) -> Vec<PathBuf> {
        let Ok(projects) = fs::read_dir(&self.projects_root) else {
            return Vec::new();
        };
        let mut sessions: Vec<PathBuf> = Vec::new();
        for project in projects.flatten() {
            let project_dir = project.path();
            if !project_dir.is_dir() {
                continue;
            }
            let Ok(entries) = fs::read_dir(&project_dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let session_dir = entry.path();
                if !session_dir.is_dir() || !session_dir.join(MEDIA_DIR).is_dir() {
                    continue;
                }
                sessions.push(session_dir);
            }
        }
        sessions.sort();
        sessions
    }

    /// 会话的媒体根：`<session-data-dir>/media`。
    pub fn media_root(&self, session_dir: &Path) -> PathBuf {
        session_dir.join(MEDIA_DIR)
    }

    /// 类型目录：`<session-data-dir>/media/<type>`。
    pub fn type_dir(&self, session_dir: &Path, media_type: MediaType) -> PathBuf {
        self.media_root(session_dir)
            .join(media_type_name(media_type))
    }

    /// 媒体文件：`<session-data-dir>/media/<type>/<id>`。
    pub fn media_file(&self, session_dir: &Path, media_type: MediaType, id: &str) -> PathBuf {
        self.type_dir(session_dir, media_type).join(id)
    }
}

/// 文件的修改时间；读不到时为空。
fn modified_time(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

/// 当前 Unix 毫秒时间戳；系统时间早于纪元时返回 `0`。
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0_u64)
}

/// `SystemTime` 转 Unix 毫秒；读不到或早于纪元时返回 `0`。
pub fn system_time_ms(time: Option<SystemTime>) -> u64 {
    time.and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0_u64)
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_media/path_tests.rs"]
mod path_tests;
