// 各测试文件合并成一个测试二进制，避免每个文件都整体静态链接一遍 server。
// 合并的文件放在 integration/ 下并在这里声明。tests/ 顶层的文件由 Cargo 自动发现、各自单独编译，
// 会改进程环境变量、cwd 或装全局 tracing subscriber 的放在顶层。
// CI 按名字跑其中的用例时用 `--test integration <文件名>::…`。
#[path = "integration/approval_receipts.rs"]
mod approval_receipts;
#[path = "integration/attachment_gc_recovery.rs"]
mod attachment_gc_recovery;
#[path = "integration/audit_retention.rs"]
mod audit_retention;
#[path = "integration/backup_recovery.rs"]
mod backup_recovery;
#[path = "integration/browser_bootstrap.rs"]
mod browser_bootstrap;
#[path = "integration/builtin_persistence_cli.rs"]
mod builtin_persistence_cli;
#[path = "integration/checkpoint_credential.rs"]
mod checkpoint_credential;
#[path = "integration/cli_settings.rs"]
mod cli_settings;
#[path = "integration/device_credentials.rs"]
mod device_credentials;
#[path = "integration/diagnostic_export.rs"]
mod diagnostic_export;
#[path = "integration/feature_flags.rs"]
mod feature_flags;
#[path = "integration/http_plugin_admin.rs"]
mod http_plugin_admin;
#[path = "integration/http_shutdown.rs"]
mod http_shutdown;
#[path = "integration/http_status_stop.rs"]
mod http_status_stop;
#[path = "integration/http_updates.rs"]
mod http_updates;
#[path = "integration/model_stream_signals.rs"]
mod model_stream_signals;
#[path = "integration/platform_shutdown.rs"]
mod platform_shutdown;
#[path = "integration/policy_audit.rs"]
mod policy_audit;
#[path = "integration/product_cli.rs"]
mod product_cli;
#[path = "integration/resident_sdk.rs"]
mod resident_sdk;
#[path = "integration/runtime_v2.rs"]
mod runtime_v2;
#[path = "integration/rust_sdk.rs"]
mod rust_sdk;
#[path = "integration/session_branches.rs"]
mod session_branches;
#[path = "integration/session_catalog.rs"]
mod session_catalog;
#[path = "integration/session_lifecycle.rs"]
mod session_lifecycle;
#[path = "integration/session_messages.rs"]
mod session_messages;
#[path = "integration/session_subagent_transcript.rs"]
mod session_subagent_transcript;
#[path = "integration/session_write_contention.rs"]
mod session_write_contention;
#[path = "integration/shared_core_cli.rs"]
mod shared_core_cli;
#[path = "integration/snapshot_threshold.rs"]
mod snapshot_threshold;
#[path = "integration/websocket_controls.rs"]
mod websocket_controls;
#[path = "integration/worker_startup.rs"]
mod worker_startup;
