## 1. 工具进度由工具运行时发布

文件: `crates/core-contracts/src/context.rs`（契约仓）、`crates/core-contracts/tests/contracts.rs`（契约仓）、`crates/tool-execution-contracts/src/services/tool_runtime.rs`（契约仓）

- [x] 1.1 Write tests for `CallContext` origin fields — anchor: crates/core-contracts/tests/contracts.rs::tool_origin_defaults_to_absent_and_survives_clone
- [x] 1.2 Implement `CallContext::agent_instance_id` and `CallContext::tool_message_id` — anchor: crates/core-contracts/src/context.rs::CallContext
- [x] 1.3 Implement `ToolProgressNotice::message_id` — anchor: crates/tool-execution-contracts/src/services/tool_runtime.rs::ToolProgressNotice

文件: `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/tool_runtime.rs`、`crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/tool_execution_invoke.rs`

- [x] 1.4 Write tests for origin propagation — anchor: crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop_tool_batch.rs::prepare_passes_origin_to_call_context
- [x] 1.5 Implement origin propagation in `prepare_tool` and `tool_request_context` — anchor: crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/tool_runtime.rs::tool_request_context
- [x] 1.6 Pass the message location from `BatchRuntime::prepare` — anchor: crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/tool_execution_invoke.rs::prepare

## 2. Agent Runtime 移除进度登记与监听

文件: `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/engine.rs`、`crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/mod.rs`、`crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/tool_execution_invoke.rs`、`crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/runtime.rs`、`crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/runtime/controller.rs`、`crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/runtime/tool_progress.rs`

- [x] 2.1 Remove `ToolProgressSites` and `ToolProgressSite` — anchor: crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/engine.rs::ToolProgressSites
- [x] 2.2 Remove the registration in `notify_tool_started` and the removal in `notify_tool_completed` — anchor: crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/tool_execution_invoke.rs::notify_tool_started
- [x] 2.3 Delete the progress listener and its registration — anchor: crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/runtime/tool_progress.rs
- [x] 2.4 Restore `publish_public_event` to `pub(super)` — anchor: crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/public_events.rs::publish

## 3. 工具运行时发布公开进度事件

文件: `crates/core/plugins/tools-and-extensions/tool-runtime/Cargo.toml`、`crates/core/plugins/tools-and-extensions/tool-runtime/src/runtime/mod.rs`、`crates/core/plugins/tools-and-extensions/tool-runtime/src/runtime/engine.rs`、`crates/core/plugins/tools-and-extensions/tool-runtime/src/runtime/progress_publication.rs`

- [x] 3.1 Write tests for progress publication — anchor: crates/core/plugins/tools-and-extensions/tool-runtime/tests/unit/runtime/progress_publication.rs::progress_with_full_origin_is_published_under_the_tool_scope
- [x] 3.2 Add the `core-runtime-services` dependency — anchor: crates/core/plugins/tools-and-extensions/tool-runtime/Cargo.toml
- [x] 3.3 Implement the progress publisher — anchor: crates/core/plugins/tools-and-extensions/tool-runtime/src/runtime/progress_publication.rs::publish_progress
- [x] 3.4 Call the publisher from `publish_progress` — anchor: crates/core/plugins/tools-and-extensions/tool-runtime/src/runtime/engine.rs::publish_progress
- [x] 3.5 Carry `message_id` on the progress notice — anchor: crates/core/plugins/tools-and-extensions/tool-runtime/src/runtime/engine.rs::publish_progress
