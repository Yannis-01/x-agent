//! 会话接口与会话实现共用的名称映射与校验。
//!
//! 放在契约层，让 HTTP 接口和会话插件使用同一份实现：权限模式名称只在这里定义一次，
//! 会话 ID 的形状校验也只有一个来源。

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

/// 校验会话 ID 为 UUID 形状（8-4-4-4-12 十六进制，大小写不敏感）。
///
/// 必须在把 ID 拼进路径之前调用，以拦住 `../x` 之类的目录穿越输入。只校验形状，不校验
/// 版本位与变体位；非法 ID 返回 [`TranscriptError::BackendUnavailable`]。
pub fn validate_session_id(session_id: &SessionId) -> Result<(), TranscriptError> {
    let value = session_id.as_str();
    let bytes = value.as_bytes();
    let valid = bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                *byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        });
    if valid {
        Ok(())
    } else {
        Err(TranscriptError::BackendUnavailable {
            session_id: value.to_owned(),
        })
    }
}
