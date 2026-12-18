// 各测试文件合并成一个测试二进制，避免每个文件都整体静态链接一遍依赖。
// 合并的文件放在 integration/ 下并在这里声明。tests/ 顶层的文件由 Cargo 自动发现、各自单独编译，
// 会改进程环境变量或装全局 tracing subscriber 的放在顶层。
// support 只在这里声明一次，各模块用 `use crate::support;`：它内部按 crate::support 引用自身。
#[path = "integration/codeagent_compact.rs"]
mod codeagent_compact;
#[path = "integration/codeagent_compact_llm.rs"]
mod codeagent_compact_llm;
#[path = "integration/codeagent_compact_range.rs"]
mod codeagent_compact_range;
#[path = "integration/codeagent_compact_range_tool.rs"]
mod codeagent_compact_range_tool;
#[path = "integration/codeagent_compact_replace_anchor.rs"]
mod codeagent_compact_replace_anchor;
#[path = "integration/codeagent_context_attachments_loop.rs"]
mod codeagent_context_attachments_loop;
#[path = "integration/codeagent_context_prompt_optimize_http.rs"]
mod codeagent_context_prompt_optimize_http;
#[path = "integration/codeagent_context_prompt_suggestion_http.rs"]
mod codeagent_context_prompt_suggestion_http;
#[path = "integration/codeagent_context_token_meter.rs"]
mod codeagent_context_token_meter;
#[path = "integration/codeagent_file_backup_http.rs"]
mod codeagent_file_backup_http;
#[path = "integration/codeagent_message_meta.rs"]
mod codeagent_message_meta;
#[path = "integration/codeagent_session.rs"]
mod codeagent_session;
#[path = "integration/codeagent_session_export_http.rs"]
mod codeagent_session_export_http;
#[path = "integration/codeagent_session_fork.rs"]
mod codeagent_session_fork;
#[path = "integration/codeagent_session_fork_http.rs"]
mod codeagent_session_fork_http;
#[path = "integration/codeagent_session_history.rs"]
mod codeagent_session_history;
#[path = "integration/codeagent_session_meta.rs"]
mod codeagent_session_meta;
#[path = "integration/codeagent_session_meta_fork.rs"]
mod codeagent_session_meta_fork;
#[path = "integration/codeagent_session_revert.rs"]
mod codeagent_session_revert;
#[path = "integration/codeagent_session_worktree.rs"]
mod codeagent_session_worktree;
#[path = "integration/codeagent_support.rs"]
mod codeagent_support;
#[path = "integration/codeagent_transcript.rs"]
mod codeagent_transcript;
#[path = "integration/codeagent_transcript_compat.rs"]
mod codeagent_transcript_compat;
#[path = "integration/codeagent_transcript_compat_handover.rs"]
mod codeagent_transcript_compat_handover;
#[path = "integration/codeagent_transcript_jsonl.rs"]
mod codeagent_transcript_jsonl;
#[path = "integration/context_llm_http_blackbox.rs"]
mod context_llm_http_blackbox;
#[path = "integration/context_llm_services.rs"]
mod context_llm_services;
#[path = "integration/session_attachment_blackbox.rs"]
mod session_attachment_blackbox;
#[path = "integration/session_compact_auto_abort_blackbox.rs"]
mod session_compact_auto_abort_blackbox;
#[path = "integration/session_compact_range_blackbox.rs"]
mod session_compact_range_blackbox;
#[path = "integration/session_message_blackbox.rs"]
mod session_message_blackbox;
#[path = "integration/storage_attachment_gc.rs"]
mod storage_attachment_gc;
#[path = "integration/storage_audit_retention.rs"]
mod storage_audit_retention;
#[path = "integration/storage_migrations.rs"]
mod storage_migrations;
#[path = "integration/storage_model_credentials.rs"]
mod storage_model_credentials;
#[path = "integration/storage_notifications.rs"]
mod storage_notifications;
#[path = "integration/storage_operator_maintenance.rs"]
mod storage_operator_maintenance;
#[path = "integration/storage_plugin_admin_audit.rs"]
mod storage_plugin_admin_audit;
#[path = "integration/storage_plugin_business_state.rs"]
mod storage_plugin_business_state;
#[path = "integration/storage_plugin_revocations.rs"]
mod storage_plugin_revocations;
#[path = "integration/storage_plugin_state.rs"]
mod storage_plugin_state;
#[path = "integration/storage_profile_snapshots.rs"]
mod storage_profile_snapshots;
#[path = "integration/storage_rate_limit_audit.rs"]
mod storage_rate_limit_audit;
#[path = "integration/storage_session_branch_command.rs"]
mod storage_session_branch_command;
#[path = "integration/storage_session_deletion.rs"]
mod storage_session_deletion;
#[path = "integration/storage_session_deletion_store.rs"]
mod storage_session_deletion_store;
#[path = "integration/storage_session_export.rs"]
mod storage_session_export;
#[path = "integration/storage_storage_capacity.rs"]
mod storage_storage_capacity;
#[path = "integration/storage_turn_admission.rs"]
mod storage_turn_admission;
#[path = "support/mod.rs"]
mod support;
