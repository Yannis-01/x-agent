//! Context and session components hosted by the `session_management` L2 crate.
//!
//! Each component keeps its own responsibility module with the business implementation;
//! its Cordis lifecycle adapter lives in `src/plugin/codeagent/<component>.rs`.
pub mod compact;
pub mod compact_auto;
pub mod compact_history_prune;
pub mod compact_llm;
pub mod compact_prepare;
pub mod compact_range;
pub mod compact_reactive;
pub mod context;
pub mod context_adapter;
pub mod context_attachments;
pub mod context_btw;
pub mod context_prompt;
pub mod context_prompt_llm;
pub mod context_prompt_optimize;
pub mod context_prompt_suggestion;
pub mod context_recap;
pub mod context_token_meter;
pub mod file_backup;
pub mod model_service;
pub mod session;
pub mod session_archive;
pub mod session_export;
pub(crate) mod session_gate;
pub mod session_history;
pub mod session_media;
pub mod session_meta;
pub mod session_meta_cwd;
pub mod session_meta_tag;
pub mod session_meta_title;
pub mod session_revert;
pub mod session_statusline;
pub mod session_worktree;
pub mod transcript;
pub mod transcript_jsonl;
pub mod workspace_trust;
