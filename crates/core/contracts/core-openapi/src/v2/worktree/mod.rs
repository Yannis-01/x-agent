mod worktree_exit;
pub use worktree_exit::WORKTREE_EXIT;
/// V2 契约目录收录的工作树会话退出操作。
pub const CONTRACTS: &[&crate::SdkContract] = &[&WORKTREE_EXIT];
