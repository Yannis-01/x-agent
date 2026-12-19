//! 六种内置权限模式：每种模式一个实现，通过模式 ID 被查找，编排代码不出现模式名分支。
#![warn(missing_docs)]
pub mod accept_edits_mode;
pub mod auto_mode;
pub mod bypass_permissions_mode;
pub mod default_mode;
pub mod dont_ask_mode;
mod model_auto_classifier;
pub mod plan_mode;
use crate::contracts::permission::*;
pub use accept_edits_mode::AcceptEditsMode;
pub use auto_mode::{
    AutoClassifier, AutoClassify, AutoMode, CLASSIFIER_UNAVAILABLE_ASK,
    CLASSIFIER_UNAVAILABLE_DENY, CLASSIFIER_UNAVAILABLE_READ_ONLY,
};
pub use bypass_permissions_mode::BypassPermissionsMode;
pub use default_mode::DefaultMode;
pub use dont_ask_mode::DontAskMode;
pub use model_auto_classifier::{ModelAutoClassifier, parse_auto_classify_reply};
pub use plan_mode::PlanMode;
use serde_json::Value;
use std::path::Path;

/// default 模式的 ID。
pub const DEFAULT_MODE_ID: &str = "default";
/// plan 模式的 ID。
pub const PLAN_MODE_ID: &str = "plan";
/// acceptEdits 模式的 ID。
pub const ACCEPT_EDITS_MODE_ID: &str = "acceptEdits";
/// bypassPermissions 模式的 ID。
pub const BYPASS_PERMISSIONS_MODE_ID: &str = "bypassPermissions";
/// dontAsk 模式的 ID。
pub const DONT_ASK_MODE_ID: &str = "dontAsk";
/// auto 模式的 ID。
pub const AUTO_MODE_ID: &str = "auto";
/// 内置模式使用的模式状态格式。
pub const BUILTIN_MODE_STATE_SCHEMA: &str = "builtin-mode/v1";

/// 从工具输入里读取是否只读；没有标明时按写操作处理。
pub fn is_read_only(eval: &Evaluation) -> bool {
    eval.request
        .input
        .get("isReadOnly")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// 从工具输入里读取工具已展开的绝对路径；没有路径时为 None。
pub fn resolved_file_path(eval: &Evaluation) -> Option<&str> {
    eval.request
        .input
        .get("resolvedFilePath")
        .and_then(Value::as_str)
        .filter(|p| !p.trim().is_empty())
}

/// 判断工具输入里的路径是否在当前会话允许的目录内。
pub fn is_path_in_working_directory(eval: &Evaluation) -> bool {
    resolved_file_path(eval)
        .map(Path::new)
        .is_some_and(|path| eval.paths.is_path_in_working_directory(path))
}

/// 构造一条带原因的判断意见。
pub fn mode_vote(vote: DecisionVote, reason: &str) -> VoteWithReason {
    VoteWithReason {
        vote,
        reason: reason.to_owned(),
    }
}

/// 内置模式的描述：使用固定的状态格式。
pub fn builtin_descriptor(mode_id: &str) -> ModeDescriptor {
    ModeDescriptor {
        mode_id: mode_id.to_owned(),
        state_schema: BUILTIN_MODE_STATE_SCHEMA.into(),
    }
}

/// 内置模式默认可用。
pub fn always_available<'a>(_: &'a SessionSnapshot) -> PermissionFuture<'a, bool> {
    Box::pin(async { Ok(true) })
}

/// 进入和退出时不改变模式状态。
pub fn keep_state<'a>(_: &'a ModeTransition, state: Value) -> PermissionFuture<'a, Value> {
    Box::pin(async move { Ok(state) })
}
