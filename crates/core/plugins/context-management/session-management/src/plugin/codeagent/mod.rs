//! L0 上下文与会话组件的 Cordis 生命周期适配器。
//!
//! 每个文件对应 `src/codeagent/<组件>/` 下的一个业务模块，只负责生命周期与服务发布；
//! 本目录与同级的原有适配器（`sessions`、`storage`、`turn_storage`）分开存放。

pub mod compact;
pub mod compact_auto;
pub mod compact_http;
pub mod compact_llm;
pub mod compact_prepare;
pub mod compact_range;
pub mod compact_reactive;
pub mod context;
pub mod context_adapter;
pub mod context_attachments;
pub mod context_btw;
pub mod context_dtb;
pub mod context_history_prune;
pub mod context_loopdetect;
pub mod context_persist;
pub mod context_prompt;
pub mod context_prompt_llm;
pub mod context_prompt_optimize;
pub mod context_prompt_suggestion;
pub mod context_recap;
pub mod context_token_meter;
pub mod file_backup;
pub mod session;
pub mod session_archive;
mod session_diff_http;
pub mod session_export;
pub mod session_fork;
pub mod session_history;
pub mod session_media;
pub mod session_meta;
pub mod session_meta_cwd;
pub mod session_meta_gitbranch;
pub mod session_meta_tag;
pub mod session_meta_title;
pub mod session_meta_usage;
pub mod session_revert;
pub mod session_statusline;
mod session_view;
pub mod session_worktree;
pub mod transcript;
pub mod transcript_jsonl;
