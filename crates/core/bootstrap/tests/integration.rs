// 各测试文件合并成一个测试二进制，避免每个文件都整体静态链接一遍 bootstrap。
// 合并的文件放在 integration/ 下并在这里声明。tests/ 顶层的文件由 Cargo 自动发现、各自单独编译：
// 会改进程环境变量的，以及 platform_login
// （它重新执行自身的 fixture 用例时栈溢出会 abort 整个进程，合并进来会拖垮其它用例）。
#[path = "integration/agent_coordination_startup.rs"]
mod agent_coordination_startup;
#[path = "integration/agent_runtime_plugin.rs"]
mod agent_runtime_plugin;
#[path = "integration/bootstrap_route_inventory.rs"]
mod bootstrap_route_inventory;
#[path = "integration/cross_host_inventory.rs"]
mod cross_host_inventory;
#[path = "integration/declarative_hooks.rs"]
mod declarative_hooks;
#[path = "integration/default_plan_order.rs"]
mod default_plan_order;
#[path = "integration/execution_plans_startup.rs"]
mod execution_plans_startup;
#[path = "integration/file_system.rs"]
mod file_system;
#[path = "integration/host_assembly.rs"]
mod host_assembly;
#[path = "integration/model_catalog.rs"]
mod model_catalog;
#[path = "integration/permission_events_stream.rs"]
mod permission_events_stream;
#[path = "integration/permission_http.rs"]
mod permission_http;
#[path = "integration/plan_tools_startup.rs"]
mod plan_tools_startup;
#[path = "integration/plugin_endpoints.rs"]
mod plugin_endpoints;
#[path = "integration/question_http.rs"]
mod question_http;
#[path = "integration/revert_context_http.rs"]
mod revert_context_http;
#[path = "integration/revert_removal_events.rs"]
mod revert_removal_events;
#[path = "integration/server_lifecycle.rs"]
mod server_lifecycle;
#[path = "integration/session_archive_http.rs"]
mod session_archive_http;
#[path = "integration/session_cd_trust_blackbox.rs"]
mod session_cd_trust_blackbox;
#[path = "integration/session_close_delete_cleanup.rs"]
mod session_close_delete_cleanup;
#[path = "integration/session_cwd_blackbox.rs"]
mod session_cwd_blackbox;
#[path = "integration/session_cwd_events_blackbox.rs"]
mod session_cwd_events_blackbox;
#[path = "integration/session_fork.rs"]
mod session_fork;
#[path = "integration/session_permission_mode_http.rs"]
mod session_permission_mode_http;
#[path = "integration/session_update_http.rs"]
mod session_update_http;
#[path = "integration/side_question_http.rs"]
mod side_question_http;
#[path = "integration/skill_command_routes.rs"]
mod skill_command_routes;
#[path = "integration/startup_without_restart.rs"]
mod startup_without_restart;
#[path = "integration/storage.rs"]
mod storage;
#[path = "integration/subagent_dispatch_blackbox.rs"]
mod subagent_dispatch_blackbox;
#[path = "integration/tool_runtime.rs"]
mod tool_runtime;
