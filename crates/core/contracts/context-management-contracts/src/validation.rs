//! 会话接口与会话实现共用的名称映射与校验。
//!
//! 放在契约层，让 HTTP 接口和会话插件使用同一份实现：权限模式名称只在这里定义一次，
//! 会话 ID 的文件名安全性校验也只有一个来源。

use crate::SessionId;
use crate::context::context_token_meter::PermissionMode;
use crate::transcript::TranscriptError;

/// 权限模式在对外接口与转录里的名称。
pub const fn permission_mode_name(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::AcceptEdits => "acceptEdits",
        PermissionMode::BypassPermissions => "bypassPermissions",
        PermissionMode::Default => "default",
        PermissionMode::DontAsk => "dontAsk",
        PermissionMode::Plan => "plan",
        PermissionMode::Auto => "auto",
    }
}

/// 由名称解析权限模式；无法识别的名称返回 `None`。
pub fn parse_permission_mode(name: &str) -> Option<PermissionMode> {
    [
        PermissionMode::AcceptEdits,
        PermissionMode::BypassPermissions,
        PermissionMode::Default,
        PermissionMode::DontAsk,
        PermissionMode::Plan,
        PermissionMode::Auto,
    ]
    .into_iter()
    .find(|mode| permission_mode_name(*mode) == name)
}

/// 会话 ID 的字节上限：文件名上限 255 字节，留出转录后缀 `.v2.jsonl` 的 9 字节。
pub const SESSION_ID_MAX_BYTES: usize = 246;

/// 不能直接当文件名的主干：Windows 保留设备名，大小写不敏感，带扩展名的写法同样不接受。
const RESERVED_FILE_STEMS: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// 校验会话 ID 能直接当作单段文件名（同时也是单段目录名）使用。
///
/// 会话 ID 会拼进 `{project_dir}/{session_id}.v2.jsonl` 与 `{project_dir}/{session_id}/`，所以
/// 这里只拦住「不能当文件名」的输入，**不约束形状**：UUID 只是默认生成形态，调用方可以传任意
/// 字符串。判定按 Windows 的口径取跨平台交集（Windows 的限制更严，同一条规则在 POSIX 上同样
/// 安全）：
/// - 空串、`.`、`..`，以及结尾是空格或点的写法；
/// - 路径分隔符 `/`、`\`，控制字符与 NUL，Windows 的保留字符 `< > : " | ? *`；
/// - Windows 保留设备名（`CON`、`PRN`、`AUX`、`NUL`、`COM1`–`COM9`、`LPT1`–`LPT9`，带扩展名的
///   写法如 `CON.txt` 同样不接受）；
/// - 超过 [`SESSION_ID_MAX_BYTES`] 字节，落到磁盘会因文件名过长失败。
///
/// 必须在把 ID 拼进路径之前调用，以拦住 `../x` 之类的目录穿越输入；非法 ID 返回
/// [`TranscriptError::BackendUnavailable`]。
pub fn validate_session_id(session_id: &SessionId) -> Result<(), TranscriptError> {
    let value = session_id.as_str();
    if is_file_name(value) {
        Ok(())
    } else {
        Err(TranscriptError::BackendUnavailable {
            session_id: value.to_owned(),
        })
    }
}

/// 一个字符串能否直接当作单段文件名使用。
fn is_file_name(value: &str) -> bool {
    if value.len() > SESSION_ID_MAX_BYTES {
        return false;
    }
    if value.is_empty() || value == "." || value == ".." {
        return false;
    }
    if value.ends_with(' ') || value.ends_with('.') || value.chars().any(is_forbidden_char) {
        return false;
    }
    // 保留设备名按第一个点之前的主干判定：`CON`、`CON.txt` 在 Windows 上同样不可用。
    let stem = value.split('.').next().unwrap_or(value);
    !RESERVED_FILE_STEMS
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
}

/// 文件名里不允许出现的字符：路径分隔符、控制字符，以及 Windows 的保留字符。
fn is_forbidden_char(ch: char) -> bool {
    ch.is_control() || matches!(ch, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*')
}

#[cfg(test)]
#[path = "../tests/unit/validation/tests.rs"]
mod tests;
