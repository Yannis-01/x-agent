//! `context-persist` 媒体落盘与错误归因的单元测试：真实临时 `config_home` 落盘、媒体 URI 回执、
//! 空间策略注册、errno 按码归因与文本回退、retryable 映射。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use context_management_contracts::SessionId;
use context_management_contracts::session::service::SessionMediaService;
use context_management_contracts::session::session_media::{MediaError, MediaFilter, MediaType};

use super::*;
use crate::codeagent::session_media::SessionMedia;

const SID: &str = "11111111-1111-4111-8111-111111111111";

fn sid() -> SessionId {
    SessionId::new(SID)
}

/// 本平台的「磁盘写满」原始 OS errno：POSIX `ENOSPC = 28`，Win32 `ERROR_DISK_FULL = 112`。
#[cfg(unix)]
const ENOSPC_CODE: i32 = 28_i32;
#[cfg(windows)]
const ENOSPC_CODE: i32 = 112_i32;

/// 本平台的「只读文件系统」原始 OS errno：POSIX `EROFS = 30`，Win32 `ERROR_WRITE_PROTECT = 19`。
#[cfg(unix)]
const EROFS_CODE: i32 = 30_i32;
#[cfg(windows)]
const EROFS_CODE: i32 = 19_i32;

/// 本平台的「权限不足」原始 OS errno：POSIX `EACCES = 13`，Win32 `ERROR_ACCESS_DENIED = 5`。
#[cfg(unix)]
const EACCES_CODE: i32 = 13_i32;
#[cfg(windows)]
const EACCES_CODE: i32 = 5_i32;

/// 两个平台都没有映射的码：按「未知」归因，不回退文本。
const UNKNOWN_CODE: i32 = 4096_i32;

fn session_dir(home: &Path) -> PathBuf {
    let directory = home.join("projects").join("project").join(SID);
    std::fs::create_dir_all(&directory).expect("session directory");
    directory
}

fn service(home: &Path) -> Arc<SessionMediaService> {
    Arc::new(SessionMediaService {
        api: Box::new(SessionMedia::new(home).expect("session media")),
    })
}

#[test]
fn space_control_targets_plain_tool_results_with_one_gib_cap() {
    let control = tool_result_space_control();
    assert_eq!(control.media_type, MediaType::Plain);
    assert_eq!(control.subtype.as_deref(), Some(TOOL_RESULT_MEDIA_SUBTYPE));
    assert_eq!(control.max_bytes, Some(1_073_741_824_u64));
    assert_eq!(control.max_bytes, Some(TOOL_RESULT_MEDIA_MAX_BYTES));
    assert!(control.max_entries.is_none());
    assert!(control.max_age.is_none());
}

#[test]
fn retryable_is_false_only_for_the_three_terminal_errnos() {
    assert!(!retryable_for_errno(Some("ENOSPC")));
    assert!(!retryable_for_errno(Some("EMFILE")));
    assert!(!retryable_for_errno(Some("EROFS")));
    assert!(retryable_for_errno(Some("EACCES")));
    assert!(retryable_for_errno(Some("ENOENT")));
    assert!(retryable_for_errno(Some("EEXIST")));
    assert!(retryable_for_errno(None));
}

#[test]
fn display_path_swaps_the_platform_separator_for_forward_slashes() {
    let windows = Path::new("D:\\data\\media\\plain\\tool_result-1");
    assert_eq!(
        display_path_with(windows, '\\'),
        "D:/data/media/plain/tool_result-1"
    );
    assert_eq!(display_path_with(Path::new("/tmp/data"), '/'), "/tmp/data");
}

#[cfg(windows)]
#[test]
fn display_path_writes_windows_paths_with_forward_slashes() {
    assert_eq!(
        display_path(Path::new("C:\\Users\\u\\.cac\\projects")),
        "C:/Users/u/.cac/projects"
    );
}

/// Windows 的 verbatim 前缀不能进入落盘引用：直接换分隔符会得到 `//?/D:/…`，
/// 它以两个分隔符开头，会被文件工具当成网络路径（UNC）而要求审批。
#[cfg(windows)]
#[test]
fn display_path_strips_the_windows_verbatim_prefix() {
    assert_eq!(
        display_path(Path::new(r"\\?\D:\data\media\plain\tool_result-1")),
        "D:/data/media/plain/tool_result-1"
    );
}

#[test]
fn errno_is_guessed_from_error_kind_text() {
    assert_eq!(
        errno_from_io_message("no space left on device"),
        Some("ENOSPC")
    );
    assert_eq!(errno_from_io_message("storage full"), Some("ENOSPC"));
    assert_eq!(
        errno_from_io_message("read-only file system"),
        Some("EROFS")
    );
    assert_eq!(errno_from_io_message("too many open files"), Some("EMFILE"));
    assert_eq!(
        errno_from_io_message("entity already exists"),
        Some("EEXIST")
    );
    assert_eq!(errno_from_io_message("entity not found"), Some("ENOENT"));
    assert_eq!(errno_from_io_message("permission denied"), Some("EACCES"));
    assert_eq!(errno_from_io_message("other"), None);
}

#[test]
fn media_errors_map_to_stage_errno_and_retryability() {
    let missing = classify_media_error(&MediaError::NotFound);
    assert_eq!(missing.failure_stage, "mkdir");
    assert_eq!(missing.errno.as_deref(), Some("ENOENT"));
    assert!(missing.retryable);

    let unknown = classify_media_error(&MediaError::io("other"));
    assert_eq!(unknown.failure_stage, "write_file");
    assert_eq!(unknown.errno, None);
    assert!(unknown.retryable);

    let invalid_session = classify_media_error(&MediaError::InvalidSessionId);
    assert_eq!(invalid_session.failure_stage, "serialize");
    assert_eq!(invalid_session.errno, None);
    assert!(invalid_session.retryable);
}

#[test]
fn io_errors_are_attributed_by_their_raw_errno() {
    let full = classify_media_error(&MediaError::Io {
        message: "折叠后的错误文本".to_owned(),
        errno: Some(ENOSPC_CODE),
    });
    assert_eq!(full.failure_stage, "write_file");
    assert_eq!(full.errno.as_deref(), Some("ENOSPC"));
    assert!(!full.retryable, "磁盘写满重试不可恢复");

    let readonly = classify_media_error(&MediaError::Io {
        message: "折叠后的错误文本".to_owned(),
        errno: Some(EROFS_CODE),
    });
    assert_eq!(readonly.errno.as_deref(), Some("EROFS"));
    assert!(!readonly.retryable, "只读文件系统重试不可恢复");

    let denied = classify_media_error(&MediaError::Io {
        message: "折叠后的错误文本".to_owned(),
        errno: Some(EACCES_CODE),
    });
    assert_eq!(denied.errno.as_deref(), Some("EACCES"));
    assert!(denied.retryable, "权限不足在策略改变后可能恢复");
}

#[test]
fn unknown_errno_is_not_reinterpreted_from_the_message_text() {
    // 有 errno 就按码：码不认识就是「未知」，即使文本里明明写着磁盘写满。
    let unknown = classify_media_error(&MediaError::Io {
        message: "no space left on device".to_owned(),
        errno: Some(UNKNOWN_CODE),
    });
    assert_eq!(unknown.errno, None);
    assert!(unknown.retryable);
}

#[test]
fn missing_errno_falls_back_to_the_message_text() {
    let full = classify_media_error(&MediaError::Io {
        message: "no space left on device".to_owned(),
        errno: None,
    });
    assert_eq!(full.errno.as_deref(), Some("ENOSPC"));
    assert!(!full.retryable);

    let denied = classify_media_error(&MediaError::Io {
        message: "permission denied".to_owned(),
        errno: None,
    });
    assert_eq!(denied.errno.as_deref(), Some("EACCES"));
    assert!(denied.retryable);
}

#[test]
fn io_failures_carry_the_raw_os_error_of_the_original_failure() {
    // 落盘路径用 `raw_os_error()` 填 errno：`io_from` 是这条路径的唯一构造点。
    let error = std::io::Error::from_raw_os_error(ENOSPC_CODE);
    let classified = classify_media_error(&MediaError::io_from(&error));
    assert_eq!(classified.failure_stage, "write_file");
    assert_eq!(classified.errno.as_deref(), Some("ENOSPC"));
    assert!(!classified.retryable);

    // 没有 OS 错误码的失败（SQLite / 阻塞任务取消）不带 errno。
    let synthesized = std::io::Error::other("media database: locked");
    assert!(matches!(
        MediaError::io_from(&synthesized),
        MediaError::Io { errno: None, .. }
    ));
}

#[test]
fn errno_messages_follow_the_design_table() {
    assert_eq!(error_message_for_errno(Some("ENOENT")), "文件或目录不存在");
    assert_eq!(error_message_for_errno(Some("EACCES")), "权限不足");
    assert_eq!(error_message_for_errno(Some("ENOSPC")), "磁盘空间不足");
    assert_eq!(error_message_for_errno(Some("EROFS")), "文件系统只读");
    assert_eq!(error_message_for_errno(Some("EMFILE")), "文件句柄耗尽");
    assert_eq!(error_message_for_errno(Some("EEXIST")), "文件已存在");
    assert_eq!(error_message_for_errno(None), "落盘失败");
}

#[tokio::test]
async fn stores_tool_result_as_plain_media_and_returns_media_uri() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path());
    let media = service(home.path());
    let payload = b"0123456789";
    let path = store_tool_result(&media, &sid(), payload)
        .await
        .expect("store tool result");
    assert!(
        path.0.starts_with("session-media://"),
        "media URI: {}",
        path.0
    );
    assert!(path.0.contains("/plain/"), "media URI: {}", path.0);

    let loaded = media
        .api
        .load_media(&sid(), &path.0)
        .await
        .expect("load stored bytes");
    assert_eq!(loaded.as_slice(), payload);

    let filter = MediaFilter {
        media_type: Some(MediaType::Plain),
        subtype: Some(TOOL_RESULT_MEDIA_SUBTYPE.to_owned()),
        ..MediaFilter::default()
    };
    let metas = media
        .api
        .list_media(Some(&sid()), &filter)
        .await
        .expect("list tool results");
    assert_eq!(metas.len(), 1_usize);
    assert_eq!(metas[0].size_bytes, u64::try_from(payload.len()).unwrap());
    assert_eq!(metas[0].subtype.as_deref(), Some(TOOL_RESULT_MEDIA_SUBTYPE));
}

#[tokio::test]
async fn missing_session_directory_maps_to_mkdir_stage() {
    let home = tempfile::tempdir().expect("temp home");
    // 不创建会话目录：媒体服务解析不到媒体根，返回 NotFound。
    let media = service(home.path());
    let error = store_tool_result(&media, &sid(), b"payload")
        .await
        .expect_err("session directory is missing");
    assert_eq!(error.failure_stage, "mkdir");
    assert_eq!(error.errno.as_deref(), Some("ENOENT"));
    assert!(error.retryable);
}

#[tokio::test]
async fn registers_capacity_control_on_the_media_service() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path());
    let media = service(home.path());
    register_capacity_control(&media)
        .await
        .expect("register tool-result space control");
    // 策略生效后工具结果仍可正常写入（上限远大于单条结果）。
    store_tool_result(&media, &sid(), b"still writable")
        .await
        .expect("store after registration");
}

#[tokio::test]
async fn lists_only_tool_result_media_across_sessions() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path());
    let media = service(home.path());
    let other = context_management_contracts::session::session_media::MediaFilter {
        media_type: Some(MediaType::Plain),
        subtype: Some("other".to_owned()),
        ..MediaFilter::default()
    };
    media
        .api
        .to_media(&sid(), MediaType::Plain, Some("other"), b"other")
        .await
        .expect("store non tool-result plain media");
    store_tool_result(&media, &sid(), b"tool result")
        .await
        .expect("store tool result");
    let listed = list_tool_results(&media).await.expect("list tool results");
    assert_eq!(listed.len(), 1_usize);
    assert_eq!(
        listed[0].subtype.as_deref(),
        Some(TOOL_RESULT_MEDIA_SUBTYPE)
    );
    let others = media
        .api
        .list_media(Some(&sid()), &other)
        .await
        .expect("list other plain media");
    assert_eq!(others.len(), 1_usize);
}
