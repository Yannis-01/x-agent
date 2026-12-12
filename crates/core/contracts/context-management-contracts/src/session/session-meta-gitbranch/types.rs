//! session-meta-gitbranch 的数据结构。
//!
//! 当前分支不是会话头的字段，经 session-meta 的统一 KV 存取：事实是转录里的
//! `MetadataChanged` 事件，`session/updated` 由 session-meta 在耐久提交后统一发布一次。
//! 会话对象的 `gitBranch` 从这里投影，取值语义与契约一致：
//!
//! - `String`：已探测到当前分支；
//! - `null`：已探测，当前工作目录不是 git 仓库或处于游离 HEAD（契约的可空值正是为这种
//!   "确定没有分支"准备）；
//! - 键缺席：尚未探测（插件未挂载、git 服务缺席或会话还没建立过）。

/// 分支插件写入会话元数据时使用的写入方名。
///
/// `SessionMetaApi::get_session_metas` 返回的快照按 `(plugin_name, name)` 索引；读取分支字段的
/// 消费方用这个常量而不是字面量，避免写入方改名后读不到。
pub const GIT_BRANCH_PLUGIN_NAME: &str = "session-meta-gitbranch";

/// 当前 git 分支在元数据里的字段名。
pub const GIT_BRANCH: &str = "git_branch";
