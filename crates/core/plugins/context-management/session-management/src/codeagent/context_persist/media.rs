//! 落盘到会话媒体服务，以及目录容量控制与错误归因。
//!
//! 落盘路径由会话媒体服务决定（媒体根 `{config_home}/projects`，文件在会话数据目录的
//! `media/plain/` 下），本组件只提供字节与子类型：`MediaType::Plain` +
//! `Some("tool_result")`。选 `Plain` 是因为工具结果正文是纯文本/JSON，不作为图片、音视频或
//! 复杂结构化附件参与媒体视图；选 `tool-result` 子类型是为了让 1 GiB 的空间策略只作用于
//! 工具结果落盘目录，不误删同会话的其他普通附件。回执里的路径是媒体 URI
//! （`//<sid>/plain/<id>`），不是本机文件路径。
//!
//! # 分工（容量控制）
//!
//! 清理动作由媒体服务的空间策略承担：[`register_capacity_control`] 注册
//! `(Plain, tool-result, max_bytes = 1 GiB)`，媒体服务按最旧优先移除并保护最新一个文件。
//! 本组件只在清理前后经 [`list_tool_results`] 测量总量，把差值包装成
//! `EnforceMaxTotalSizeResult`（薄封装，不自己删文件）。媒体索引只提供字节数，结果的
//! `chars_before` / `chars_after` 实际填的是字节总量。
//!
//! # 错误归因
//!
//! 媒体服务的 `MediaError::Io` 带原始 OS errno（`std::io::Error::raw_os_error()`）；
//! [`classify_media_error`] 的判定顺序是 **先按 errno 码、再回退文本**：
//!
//! | 现象 | stage | errno | retryable |
//! |---|---|---|---|
//! | 会话目录/媒体根不存在（`NotFound`） | `mkdir` | ENOENT | true |
//! | 写文件 IO 异常（`Io { errno: Some(code) }`） | `write_file` | [`errno_name_from_code`] 按平台映射 ENOSPC/EACCES/EROFS/EMFILE/EEXIST/ENOENT 时填对应码，未映射的码为空 | ENOSPC/EMFILE/EROFS 为 false，其余 true |
//! | 写文件 IO 异常（`Io { errno: None }`，如 SQLite） | `write_file` | 文本命中 ENOSPC/EACCES/EROFS/EMFILE/EEXIST/ENOENT 时填对应码 | 同上 |
//! | 请求形状非法（会话 ID / 子类型 / 路径 / ID） | `serialize` | 无 | true |
//! | 策略拒绝 / 缓存未命中 | `write_file` | 无 | true |
//!
//! 「有 errno 就按码」是硬口径：码未映射到已知类别时回执的 `errno` 为空，**不再**用错误文本
//! 猜类别——文本只作没有 errno 时的回退。errno 取值跨平台不同（POSIX 与 Win32 码不同），
//! 映射由 [`errno_name_from_code`] 按平台给出，调用方不要把某个平台的数值当跨平台常量。
//!
//! 错误到用户可读消息的映射见 [`error_message_for_errno`]。

use context_management_contracts::SessionId;
use context_management_contracts::context::context_persist::PersistToolResultError;
use context_management_contracts::session::service::SessionMediaService;
use context_management_contracts::session::session_media::{
    MediaError, MediaFilter, MediaMeta, MediaPath, MediaSpaceControl, MediaType,
};

/// 工具结果落盘的媒体子类型。
pub const TOOL_RESULT_MEDIA_SUBTYPE: &str = "tool_result";

/// 工具结果落盘目录的容量上限：1 GiB（与设计稿 `PERSISTED_OUTPUT_MAX_TOTAL_MB` 缺省一致）。
pub const TOOL_RESULT_MEDIA_MAX_BYTES: u64 = 1024_u64 * 1024_u64 * 1024_u64;

/// 工具结果落盘目录的空间策略。
pub fn tool_result_space_control() -> MediaSpaceControl {
    MediaSpaceControl {
        media_type: MediaType::Plain,
        subtype: Some(TOOL_RESULT_MEDIA_SUBTYPE.to_owned()),
        max_entries: None,
        max_bytes: Some(TOOL_RESULT_MEDIA_MAX_BYTES),
        max_age: None,
    }
}

/// 向媒体服务注册工具结果的空间策略（注册时立即执行一次）。
pub async fn register_capacity_control(
    media: &SessionMediaService,
) -> Result<(), PersistToolResultError> {
    media
        .api
        .register_media_space_control(tool_result_space_control())
        .await
        .map_err(|error| classify_media_error(&error))
}

/// 写入一条工具结果，返回媒体 URI。
///
/// 媒体服务按 `(session_id, media_type, subtype, sha256)` 查重：同一份内容重复落盘会返回同一路径，
/// 重复事件不会各写一份文件。内容变化时新建文件，跨轮字节稳定由内存替换状态（`mustReapply`）保证。
pub async fn store_tool_result(
    media: &SessionMediaService,
    session_id: &SessionId,
    bytes: &[u8],
) -> Result<MediaPath, PersistToolResultError> {
    media
        .api
        .to_media(
            session_id,
            MediaType::Plain,
            Some(TOOL_RESULT_MEDIA_SUBTYPE),
            bytes,
        )
        .await
        .map_err(|error| classify_media_error(&error))
}

/// 写入工具结果里的一张图片，返回媒体 URI；与文本结果共用子类型，存放在图片目录下。
pub async fn store_image(
    media: &SessionMediaService,
    session_id: &SessionId,
    bytes: &[u8],
) -> Result<MediaPath, PersistToolResultError> {
    media
        .api
        .to_media(
            session_id,
            MediaType::Image,
            Some(TOOL_RESULT_MEDIA_SUBTYPE),
            bytes,
        )
        .await
        .map_err(|error| classify_media_error(&error))
}

/// 媒体 URI 对应的绝对文件路径；媒体服务不可解析时返回错误，由调用方回退到 URI。
pub async fn absolute_path(
    media: &SessionMediaService,
    session_id: &SessionId,
    uri: &str,
) -> Result<std::path::PathBuf, PersistToolResultError> {
    media
        .api
        .get_media_absolute_path(session_id, uri)
        .await
        .map_err(|error| classify_media_error(&error))
}

/// 写进落盘引用、给模型和用户看的路径文本：本平台的路径分隔符统一换成 `/`。
///
/// Windows 的反斜杠进模型请求的 JSON 后会被转义成 `\\`，模型把路径照抄回工具参数时必须再转义
/// 一次才正确，少转义一次就会把 `\t`、`\n` 这类片段变成控制字符（落盘路径固定含
/// `\tool_result-…`），多转义一次则得到找不到的路径。正斜杠不需要转义，Windows 的文件接口与
/// 工具的路径归一化都接受。verbatim 前缀必须先去掉：`\\?\D:\…` 直接换分隔符会得到
/// `//?/D:/…`，以两个分隔符开头，被工具当成网络路径（UNC）而触发本不该出现的审批。
pub fn display_path(path: &std::path::Path) -> String {
    display_path_with(
        &crate::codeagent::session::queries::simplify_verbatim(path),
        std::path::MAIN_SEPARATOR,
    )
}

/// 把 `path` 里的 `separator` 换成 `/`；分隔符本来就是 `/` 的平台原样返回。
/// `path` 必须已经去掉 verbatim 前缀，见 [`display_path`]。
fn display_path_with(path: &std::path::Path, separator: char) -> String {
    path.to_string_lossy().replace(separator, "/")
}

/// 列出全部会话的工具结果落盘条目（跨会话，与空间策略的作用域一致）。
pub async fn list_tool_results(
    media: &SessionMediaService,
) -> Result<Vec<MediaMeta>, PersistToolResultError> {
    let filter = MediaFilter {
        media_type: Some(MediaType::Plain),
        subtype: Some(TOOL_RESULT_MEDIA_SUBTYPE.to_owned()),
        ..MediaFilter::default()
    };
    media
        .api
        .list_media(None, &filter)
        .await
        .map_err(|error| classify_media_error(&error))
}

/// 把媒体错误归因成落盘失败回执。
pub fn classify_media_error(error: &MediaError) -> PersistToolResultError {
    match error {
        MediaError::NotFound => PersistToolResultError {
            failure_stage: "mkdir",
            errno: Some("ENOENT".to_owned()),
            retryable: retryable_for_errno(Some("ENOENT")),
        },
        MediaError::Io { message, errno } => {
            // 有 errno 就按码判定：码不认识是「未知」，不回退文本。
            let name = match errno {
                Some(code) => errno_name_from_code(*code),
                None => errno_from_io_message(message),
            };
            PersistToolResultError {
                failure_stage: "write_file",
                retryable: retryable_for_errno(name),
                errno: name.map(str::to_owned),
            }
        }
        MediaError::InvalidSessionId
        | MediaError::InvalidPath(_)
        | MediaError::InvalidId(_)
        | MediaError::InvalidType(_)
        | MediaError::InvalidSubtype(_) => PersistToolResultError {
            failure_stage: "serialize",
            errno: None,
            retryable: true,
        },
        MediaError::Rejected(_) | MediaError::CacheMiss | MediaError::Corrupted(_) => {
            PersistToolResultError {
                failure_stage: "write_file",
                errno: None,
                retryable: true,
            }
        }
    }
}

/// `ENOSPC` / `EMFILE` / `EROFS` 是立即重试不可恢复的，其余（含未知）标记为可重试。
pub fn retryable_for_errno(errno: Option<&str>) -> bool {
    !matches!(errno, Some("ENOSPC") | Some("EMFILE") | Some("EROFS"))
}

/// 原始 OS errno 到归因类别的映射：**按平台解释**，只覆盖本组件会为用户解释的几类。
///
/// POSIX 与 Win32 的取值域不同（同一数字在两边含义不同，例如 `13` 在 POSIX 是 `EACCES`、
/// 在 Win32 是「数据无效」），所以两个平台各自一张表；未列出的码返回 `None`，由调用方按
/// 「未知」处理，不拿文本再猜一次。
#[cfg(unix)]
pub fn errno_name_from_code(code: i32) -> Option<&'static str> {
    match code {
        2_i32 => Some("ENOENT"),
        13_i32 => Some("EACCES"),
        17_i32 => Some("EEXIST"),
        24_i32 => Some("EMFILE"),
        28_i32 => Some("ENOSPC"),
        30_i32 => Some("EROFS"),
        _ => None,
    }
}

/// Windows 的 `raw_os_error()` 取的是 Win32 错误码：按 Win32 语义映射到同一组归因类别。
#[cfg(windows)]
pub fn errno_name_from_code(code: i32) -> Option<&'static str> {
    match code {
        2_i32 | 3_i32 => Some("ENOENT"),
        4_i32 => Some("EMFILE"),
        5_i32 => Some("EACCES"),
        19_i32 => Some("EROFS"),
        39_i32 | 112_i32 => Some("ENOSPC"),
        80_i32 | 183_i32 => Some("EEXIST"),
        _ => None,
    }
}

/// 既不是 POSIX 也不是 Win32 的平台没有可解释的码域。
#[cfg(not(any(unix, windows)))]
pub fn errno_name_from_code(_code: i32) -> Option<&'static str> {
    None
}

/// 从媒体服务的错误类别文本里猜出 errno 码。
///
/// 文本来自 `io::ErrorKind` 的显示形式（如 `no space left on device`）或完整错误串。
/// 只在 `MediaError::Io` 没有原始 errno 时使用（SQLite 等非 OS 失败）。
pub fn errno_from_io_message(message: &str) -> Option<&'static str> {
    let lowered = message.to_ascii_lowercase();
    let contains_any = |needles: &[&str]| needles.iter().any(|needle| lowered.contains(needle));
    if contains_any(&[
        "no space left",
        "storage full",
        "not enough space",
        "disk full",
    ]) {
        return Some("ENOSPC");
    }
    if contains_any(&["read-only file system", "read-only filesystem", "readonly"]) {
        return Some("EROFS");
    }
    if contains_any(&["too many open files", "emfile"]) {
        return Some("EMFILE");
    }
    if contains_any(&["already exists", "file exists", "eexist"]) {
        return Some("EEXIST");
    }
    if contains_any(&["not found", "no such file", "enoent"]) {
        return Some("ENOENT");
    }
    if contains_any(&[
        "permission denied",
        "access denied",
        "operation not permitted",
    ]) {
        return Some("EACCES");
    }
    None
}

/// errno 到用户可读错误消息的映射（设计稿 trs:1557-1579）。
pub fn error_message_for_errno(errno: Option<&str>) -> &'static str {
    match errno {
        Some("ENOENT") => "文件或目录不存在",
        Some("EACCES") => "权限不足",
        Some("ENOSPC") => "磁盘空间不足",
        Some("EROFS") => "文件系统只读",
        Some("EMFILE") => "文件句柄耗尽",
        Some("EEXIST") => "文件已存在",
        _ => "落盘失败",
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_persist/media.rs"]
mod tests;
