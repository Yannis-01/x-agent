//! `session-meta-gitbranch` 插件：会话当前 git 分支的探测与落盘。

#[allow(clippy::module_inception, reason = "组件模块与所属子域同名")]
mod session_meta_gitbranch;

pub use session_meta_gitbranch::{SessionMetaGitBranch, branch_value};
