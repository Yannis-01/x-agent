# Change: 声明式 Hook stdin 兼容 sddp 外部插件

## Why

外部插件 sddp 通过 `.cac/settings.json` 注册一批 `type:"command"` 钩子。其脚本从 stdin 读
JSON、向 stdout 写 JSON，依赖 stdin 里的会话与工具运行时事实。Core 当前基础 stdin 只注入
`session_id` / `process_id` / `cwd` / `hook_event_name` / `permission_mode`，缺 `transcript_path`、
`agent_transcript_path`、`is_subagent` / `session_type`，PostToolUse 的 `tool_response` 也缺
`stdout` / `stderr` / `interrupted`。缺这些字段会导致 sddp 的遥测、快照、veda 门控、子代理
修复回写等链路失效。

输出消费侧（decision:block / permissionDecision:deny / additionalContext / exit code）Core 已
兼容，本批只补 stdin 输入侧。

## What Changes

- 基础 stdin 补 `transcript_path`（P0-1）。
- SubagentStop 补 `agent_transcript_path`（P0-2）。
- PostToolUse 的 `tool_response` 补 `stdout` / `stderr` / `interrupted`（P0-3）。
- 基础 stdin 补 `is_subagent` / `session_type`（P1-1）。

前置于本批，MR #571（`81f439f`）已把 `session/state-restored` 与 `session/compacted` 从
`emit` 改为 `parallel`（等订阅方完成），并给转录端口加了 `get_transcript_path`。

## Capabilities

### New Capabilities

- `hook-stdin-compat`：声明式 Hook 的 stdin 补齐 sddp 依赖的会话事实与工具运行时事实。

## Impact

- `hook-management` 新增对 `TranscriptService` 的依赖（`codeagent.transcript`）。
- 其余字段从已有事件载荷派生，不改契约。
