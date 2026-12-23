# Core 目录、插件与依赖边界

SSE 事件总线的职责、发布确认和恢复协议见 [实现详设](sse-event-bus.md)，验收进度见 [交付清单](sse-event-bus-todo.md)。

目录基于 [CodeAgentDesign PR !4](https://gitcode.com/rit-cac/CodeAgentDesign/pull/4)，本轮入口、bootstrap 和教程简化对应 [Design MR !6](https://gitcode.com/rit-cac/CodeAgentDesign/merge_requests/6)，固定修订 `eb3476b`（含 Tool L0 五 L2 拆分）。本次只对齐 Core；TUI、企业实现及外部生态运行时的独立仓库和发布制品另开 MR。现有 MVP 保持可运行；下表的 MVP 不代表对应 L2 的目标业务已经全部交付。

## 目录

```text
apps/server/                 # 薄进程入口、可执行文件集成测试
crates/
  core/
    bootstrap/                       # 选择实现、装配、宿主自有路由及关停
      src/runtime.rs                 # 私有 Tokio 初始化、执行与退出支撑
    contracts/
      core-runtime-services/          # Core 专有的类型化 Service：HTTP 监听、edge/worker_host 端口与生命周期
      <插件>-contracts/               # 各业务插件的契约子 crate
      core-plugin-catalog/           # 由插件清单生成的逻辑插件目录数据
    plugins/<L1>/<L2>/               # 每个已交付 L2 唯一一个 Plugin Crate
    plugins/session-controller/      # 面向宿主的编排插件直接位于 plugins/ 下，不占业务域
    plugins/session-state/           # 会话状态和 FIFO，不依赖具体执行插件
  compatibility/
    external-wire/                  # 当前 Worker Protobuf 编译与传输类型；边界契约 C-B 的通道分帧与编解码（boundary）
    plugin-host-manager/            # 插件宿主单元的拉起、监督与空闲回收，单元请求的分发、patch 与标准事件面
    ecosystem-registry/             # 以下为待实现技术模块的说明，非空 Cargo crate
    dsh-cordis-adapter/
    opencode-adapter/
    claude-code-adapter/
    claude-mods-adapter/
  common/
    runtime-activity/                # 接纳许可、暂停代次与排空
    runtime-health/                  # 健康窗口与熔断
    plugin-package/                  # 有界验签，私有字段保护验签结果
    local-credentials/        # 本机系统凭据基础设施
contracts/                          # Proto、Schema、冻结的逻辑插件清单
profiles/                           # 已有 Profile 解析器可读取的 MVP 配置
tests/                             # 工作区验收入口说明；实际 Rust 测试随 crate
clients/{tui,web}/                   # 暂存消费端，跨仓库拆分另开 MR
docs/plugin-development/             # 插件开发教程文字
examples/plugins/                    # 可运行插件示例、Cargo 项目和测试
```

Cordis 运行时不在本仓：`cordis-rs`、`cordis-plugin-sdk`、`cordis-loader` 及其文档、API 生成链路和分层门禁在独立工程 [CodeAgent-Cordis](https://atomgit.com/rit-cac/CodeAgent-Cordis)。本仓通过根 `Cargo.toml` 的 `[workspace.dependencies]` 以 git 依赖引入前两者，跟随上游默认分支，各 crate 写 `workspace = true`；开发者和 CI 需要对 CodeAgent-Cordis 的 SSH 读权限。

`bootstrap/src/runtime.rs` 只负责执行器创建、执行入口与退出，不单独形成 crate。Context、Fiber、Registry、Service、Event 和资源生命周期仍只由 `cordis-rs` 实现。V2 对话由 `agent-runtime` 的会话 Worker 驱动。旧版持久 Turn 内核及轮询派发循环已移除。`bootstrap-runtime` 保留审批续期和维护排空。

根目录 `contracts/` 保存跨语言 Proto、JSON Schema 和逻辑插件清单；`crates/core/contracts/` 保存 Core 专有的 Service 槽、SDK 与业务插件的契约子 crate；核心插件与公共能力的领域端口和 Service 槽在独立仓 CodeAgentContracts 的各 `<名称>-contracts` crate 中。例如，`contracts/schemas/codeagent/v1/client/CreateSession.schema.json` 规定客户端 JSON 请求字段，`context-management-contracts` 中的 `SessionCreator` 规定进程内创建会话的 Rust 接口，其 `services` 模块中的 `SessionCreateService` 提供 Cordis 服务槽。传输边界负责解析、鉴权并转换为内部命令。

[插件开发教程](plugin-development/index.md)链接到 `examples/plugins/` 中的真实代码；示例继续参与 Workspace 构建与测试。`apps/server` 只是目录名，Cargo package 与发布的二进制名保持兼容。

## L2 与实现

业务插件归属下表中的一个 L1 业务域，目录为 `crates/core/plugins/<L1>/<L2>/`。协调多个业务域、直接面向宿主的编排插件不占业务域，直接放在 `crates/core/plugins/<L2>/`；这类位置由 `scripts/check_plugin_boundaries.py` 的 `ROOT_LEVEL_PLUGINS` 逐个登记，未登记的扁平目录仍被门禁拒绝。

Core 的 L2 插件、实现与预留 ID 以 [插件清单](../contracts/core-plugins.json) 为准。技能和命令两个目录（连同模型加载技能和命令所用的 `Skill`、`skill_search` 工具）、斜杠命令、扩展上下文和子代理定义由 `skill_management`、`slash_command`、`extension_context` 和 `subagent_management` 四个插件交付，MCP 客户端由 `mcp` 插件交付；目录型 Agent 插件的安装、市场与启停由 `plugin_management` 交付，它与管理签名 Worker/Wasm 包的 `extension_management` 是两类对象。插件实现随相应入口和配置装配。 `contracts/core-plugins.json` 固定逻辑归属和交付状态，`scripts/generate_core_plugin_catalog.py` 生成 Rust 描述符，不能手改生成文件。

产品 CLI 使用 `crates/common/cmdline-host` 和 `crates/common/cli-framework` 两个独立的 L0 插件。它们从各自的 `src/plugin.rs` 导出 Cordis 适配，复用 `crates/core/contracts/cmdline-contracts` 中的公共接口。CodeAgent 的版本和帮助由独立 L2 插件 `cli_flag_commands` 提供，`serve` 命令及其启动请求、Service 槽由独立 L2 插件 `cli_serve_commands` 提供，`plugin validate` 由独立 L2 插件 `cli_plugin_commands` 提供。
`codeagent` 挂载 `cli_tui_commands` 作为交互入口。该插件转交原始交互参数，启动独立 CodeAgentTUI 进程并管理它的生命周期。

| L1 | plugin_id | 唯一实现 crate | 当前范围 |
|---|---|---|---|
| `context-management` | `session_management` | `codeagent-plugin-session-management` | MVP |
| `context-management` | `memory_management` | `codeagent-plugin-memory-management` | MVP，记忆检索、统计、工作目录/全局/规则/agent/经验/迁移/淘汰/自动提取/定时整理（crate 内 `memory_*` 子模块） |
| `context-management` | `context_assembly` | `—` | 仅预留契约 |
| `model-management` | `model_providers` | `codeagent-plugin-model-providers` | MVP，企业仓库拆分待办 |
| `model-management` | `model_access` | `codeagent-plugin-model-access` | MVP，单 Provider 服务发布，企业仓库拆分待办 |
| `model-management` | `cac_llm` | `codeagent-plugin-cac-llm` | MVP，`cac-llm` 运行时挂载与目录装配 |
| `model-management` | `model_custom` | `codeagent-plugin-model-custom` | MVP，自定义接入配置与适配器注册 |
| `model-management` | `model_selection` | `codeagent-plugin-model-selection` | MVP，会话选模与个人默认 |
| `tools-and-extensions` | `tool_runtime` | `codeagent-plugin-tool-runtime` | MVP，通用 Runtime 与文本 MVP |
| `tools-and-extensions` | `tool_fs` | `codeagent-plugin-tool-fs` | MVP，Read/Write/Edit |
| `tools-and-extensions` | `tool_fs_search` | `codeagent-plugin-tool-fs-search` | MVP，Glob/Grep |
| `tools-and-extensions` | `tool_shell` | `codeagent-plugin-tool-shell` | MVP，Bash/PowerShell 前台 |
| `tools-and-extensions` | `tool_ask_user` | `codeagent-plugin-tool-ask-user` | MVP，AskUserQuestion |
| `tools-and-extensions` | `tool_task` | `codeagent-plugin-tool-task` | MVP，模型侧任务工具 `TaskOutput` / `TaskStop`；只依赖 `task-jobs-contracts` |
| `tools-and-extensions` | `tool_worktree` | `codeagent-plugin-tool-worktree` | MVP，模型侧隔离工作树工具 `EnterWorktree` / `ExitWorktree`；委托 `context-management-contracts` 的 `SessionWorktreeService` |
| `tools-and-extensions` | `skill_management` | `codeagent-plugin-skill-management` | MVP，提供技能和命令两个互相独立的目录：发现 `~/.cac/skills` 与 `<cwd>/.cac/skills` 下的技能并持久化启停状态，每个技能注册为 `/<name>`；配置带有命令目录时（`SkillConfig::with_commands`）在同一个插件里再发布命令目录 `codeagent.command.catalog`，发现 `.md` 命令资产，子目录映射为 `:` 命名空间并注册 `/<name>`，命令的接口、斜杠命令同步、`commands` 类型的重载和命令定义的钩子都由它完成；向 Tool Runtime 注册共享的 `Skill` 工具（技能与命令按名加载，有斜杠注册表时以注册表的归属为准，否则 command 优先）和按关键词发现技能与命令的 `skill_search` 工具。产品宿主替换本插件时，命令目录也一并由替代实现提供 |
| `tools-and-extensions` | `slash_command` | `codeagent-plugin-slash-command` | MVP，斜杠命令注册表抽象层，不硬编码命令 |
| `tools-and-extensions` | `extension_context` | `codeagent-plugin-extension-context` | MVP，把可用的技能与命令目录、已连接的 MCP 服务器和可派发的子代理作为静态附件注入每次请求；请求级求值，不写会话；订阅 `agent-runtime/agent.loop_start`，为带定义的代理注入它的系统提示和预先载入的技能；用户用 `@` 指定子代理时，在组装请求的 `post/context` 决策里通过派发服务直接派发，不经过模型 |
| `tools-and-extensions` | `subagent_management` | `codeagent-plugin-subagent-management` | MVP，发现 `~/.cac/agents` 与 `<cwd>/.cac/agents` 下的子代理定义并提供内置子代理，支持在两个目录里创建、修改和删除定义，发布 `codeagent.subagent.catalog`；只管理定义，派发与执行子代理不属于本插件 |
| `tools-and-extensions` | `mcp` | `codeagent-plugin-mcp` | MVP，读取各作用域的 MCP 服务器配置，连接启用的服务器并把它们的工具登记到 Tool Runtime；发布 `codeagent.mcp`，提供连接管理与工具调用；订阅 `agent-runtime/agent.loop_start`，为代理登记它定义里内联声明的服务器 |
| `tools-and-extensions` | `plugin_management` | `codeagent-plugin-plugin-management` | MVP，管理以 `.cac-plugin/plugin.json` 为核心的目录型插件：解析插件与市场清单，维护安装记录和市场注册表，支持用户、项目、本地三个安装范围以及启用和禁用，把已启用插件携带的技能、命令和子代理提供给各自的目录、把它携带的 MCP 服务器登记到 `codeagent.mcp`，发布 `codeagent.plugin.management`；远程来源的市场、签名包和 Worker/Wasm 运行时不属于本插件 |
| `tools-and-extensions` | `extension_management` | `codeagent-plugin-extension-management` | MVP |
| `tools-and-extensions` | `ecosystem_compatibility` | `codeagent-plugin-ecosystem-compatibility` | MVP，把 CodeAgent 扩展脚本经 Node sidecar 接入 Core 事件，消费标准事件的 patch 与 decision；通用 sidecar 运行时在 `crates/compatibility/plugin-host-manager` |
| `execution-and-scheduling` | `task_management` | `—` | 仅预留契约 |
| `execution-and-scheduling` | `execution_plans` | `codeagent-plugin-execution-plans` | MVP，已交付 goal（目标闭环）能力：用户为会话设置目标后，模型被自动续推直到目标达成、暂停或预算用完；源码在 `crates/core/plugins/execution-and-scheduling/goal/`，作为该 crate 的一部分，计划功能尚未实现 |
| `execution-and-scheduling` | `subagent` | `codeagent-plugin-subagent` | MVP，子代理派发插件：定义解析、门控、执行形态、结果台账与恢复；注册 `Agent`（派发）与 `SendMessage`（给既有子代理投递）两个工具（恒注册，不读特性开关）与两条子代理恢复 REST；发布 `SubagentService`（`codeagent.agent.subagent`）与 `SubagentMetadataService`（`codeagent.agent.subagent-metadata`）；任务端口适配器与 `agent_team` 共享（`crates/common/task-jobs-adapter`） |
| `execution-and-scheduling` | `agent_team` | `codeagent-plugin-agent-team` | MVP，团队编排插件：档案、邮箱、身份、生命周期、关闭、审批、回收与事件；注册 `TeamCreate`/`Teammate`/`TeamMessage`/`TeamDelete` 四个工具（`team.enabled` 打开才注册，关闭即不注册）与五条团队 REST；发布 `AgentTeamService`（`codeagent.agent.team`）；与 `subagent` 插件之间零依赖、零运行时调用 |
| `execution-and-scheduling` | `agent_runtime` | `codeagent-plugin-agent-runtime` | 会话调度、对话执行、Turn 检查点与恢复 |
| `execution-and-scheduling` | `background_jobs` | `codeagent-plugin-background-jobs` | MVP，进程内协作任务宿主与后台服务生命周期管理 |
| `task-jobs`（根级） | `task_jobs` | `codeagent-plugin-task-jobs` | MVP，模型侧后台任务的注册表；不占业务域 |
| `interfaces-and-services` | `http_server` | `codeagent-plugin-http-server` | MVP |
| `interfaces-and-services` | `sdk_integration` | `codeagent-plugin-sdk-integration` | MVP |
| `interfaces-and-services` | `acp_integration` | `codeagent-plugin-acp-integration` | ACP 协议接入 |
| `interfaces-and-services` | `cli_integration` | `codeagent-plugin-cli-integration` | MVP |
| `interfaces-and-services` | `cli_flag_commands` | `codeagent-plugin-cli-flag-commands` | MVP |
| `interfaces-and-services` | `cli_serve_commands` | `codeagent-plugin-cli-serve-commands` | MVP |
| `interfaces-and-services` | `cli_plugin_commands` | `codeagent-plugin-cli-plugin-commands` | MVP |
| `interfaces-and-services` | `cli_headless_commands` | `codeagent-plugin-cli-headless-commands` | MVP |
| `interfaces-and-services` | `cli_system_commands` | `codeagent-plugin-cli-system-commands` | MVP |
| `interfaces-and-services` | `cli_mcp_commands` | `codeagent-plugin-cli-mcp-commands` | MVP |
| `interfaces-and-services` | `cli_agent_commands` | `codeagent-plugin-cli-agent-commands` | MVP |
| `interfaces-and-services` | `cli_skill_commands` | `codeagent-plugin-cli-skill-commands` | MVP |
| `interfaces-and-services` | `cli_command_commands` | `codeagent-plugin-cli-command-commands` | MVP |
| `interfaces-and-services` | `cli_session_commands` | `codeagent-plugin-cli-session-commands` | MVP |
| `interfaces-and-services` | `cli_model_commands` | `codeagent-plugin-cli-model-commands` | MVP |
| `interfaces-and-services` | `cli_update_commands` | `codeagent-plugin-cli-update-commands` | MVP |
| `interfaces-and-services` | `cli_tui_commands` | `codeagent-plugin-cli-tui-commands` | MVP |
| `agent-permissions-and-security` | `authorization_and_approval` | `codeagent-plugin-authorization-and-approval` | MVP，企业仓库拆分待办 |
| `agent-permissions-and-security` | `security_checks` | `codeagent-plugin-security-checks` | MVP，企业仓库拆分待办 |
| `agent-permissions-and-security` | `permission` | `codeagent-plugin-permission` | MVP |
| `agent-permissions-and-security` | `permission_approval` | `codeagent-plugin-permission-approval` | MVP |
| `agent-permissions-and-security` | `sandbox_orchestration` | `codeagent-plugin-sandbox-orchestration` | MVP，监听工具执行事件，按沙箱配置决定命令是否进沙箱，并把沙箱配置和会话目录范围整理成统一参数 |
| `infrastructure` | `environment_management` | `codeagent-plugin-environment-management` | [环境变量注册、读取与分作用域写入](../crates/core/plugins/infrastructure/environment-management/README.md) |
| `infrastructure` | `configuration_and_feature_flags` | `codeagent-plugin-configuration-and-feature-flags` | MVP |
| `infrastructure` | `updates_and_operations` | `codeagent-plugin-updates-and-operations` | MVP |
| `infrastructure` | `plugin_framework` | `codeagent-plugin-plugin-framework` | MVP |
| `infrastructure` | `core_primitives` | `codeagent-plugin-core-primitives` | MVP |
| `infrastructure` | `fs` | `codeagent-plugin-fs` | MVP |
| `infrastructure` | `git` | `codeagent-plugin-git` | MVP，封装无状态 Git 仓库解析、无头执行、状态/HEAD 监听及 Worktree 底层原语，发布 `codeagent.git` |
| `infrastructure` | `storage` | `codeagent-plugin-storage` | 通过 `StorageService` 提供 SQLite、JSONL 和普通文件基础操作 |
| `infrastructure` | `workspace_management` | `codeagent-plugin-workspace-management` | 以会话主工作目录登记 Workspace，通过会话创建、工作目录变更与删除事件及启动对账维护会话关联；`WorkspaceService` 是插件对外的标准协议，其中 `create_workspace`、`list_workspaces`、`get_workspace` 与 HTTP 契约 `workspaces.create/list/get` 共用入参和出参类型；`find_files` 对应契约 `find.files`，在指定目录、已登记的 Workspace 目录或宿主解析的请求工作目录下按文件名和相对路径检索，遍历遵守 `.gitignore` 并跳过隐藏文件和构建产物目录，结果按相关度排序后截断；挂载失败不阻断启动；工作目录信任按 Git 仓库根目录记录在 `~/.cac.json`，提供按目录的 `workspaces.trust.query`、`workspaces.trust.update`（公开）和按标识的 `workspaces.trust.get`、`workspaces.trust.set`（内部），查询返回 16 项项目级安全风险，设置信任不触发配置应用或 MCP 加载 |
| `infrastructure` | `sandbox_isolation` | `codeagent-plugin-sandbox-isolation` | MVP |
| `infrastructure` | `hypershell` | `codeagent-plugin-hypershell` | MVP，沙箱执行插件：选择本机的沙箱程序（HyperShell 或 WinRestrictedSandbox），把统一参数转换成该沙箱的格式并运行命令。它与 `sandbox_isolation` 无关：后者承载的是插件工作进程和 WASM 宿主 |
| `infrastructure` | `runtime_diagnostics` | `codeagent-plugin-runtime-diagnostics` | MVP |
| `infrastructure` | `debug_sessions` | `codeagent-plugin-debug-sessions` | MVP |
| `infrastructure` | `identity_and_credentials` | `codeagent-plugin-identity-and-credentials` | MVP，企业仓库拆分待办 |
| `infrastructure` | `kia_checks` | `—` | 仅预留契约 |
| `observability` | `observability_service` | `codeagent-plugin-observability-service` | MVP |
| `observability` | `lightweight_memory_monitor` | `codeagent-plugin-lightweight-memory-monitor` | MVP，周期采集 Core 自身进程的内存、缺页次数与活跃会话数并保存为样本，发布 `codeagent.observability.lightweightmemory` 供只读查询，并经 ITF-I16 导出 7 项指标；采样默认关闭，由三个环境变量控制 |
| `observability` | `otel_telemetry` | `codeagent-plugin-otel-telemetry` | 可选的 [Agent 链路遥测](../crates/core/plugins/observability/otel-telemetry/README.md)，负责生成 Trace、关联 Span 并通过 OTLP/HTTP 发往指定接收端。默认关闭，宿主只负责按配置挂载和卸载。 |
| `observability` | `perf_monitor` | `codeagent-plugin-perf-monitor` | MVP，复刻旧系统 `/perf` 五接口：采样器启停、进程内存/CPU 采样、性能事件时间线与 span 热点聚合，内存环形缓冲加 JSONL 持久化；经 `PerfRecorderService`（`codeagent.observability.perf`）接收工具/模型/存储的 span 埋点 |
| `infrastructure` | `local_subprocess_executor` | `codeagent-plugin-local-subprocess-executor` | MVP |

| —（根层） | `session_state` | `codeagent-plugin-session-state` | [会话队列](session-state.md)、互斥领取、状态迁移和两种公开排队事件；由本地 `session-state-contracts` 向 Runtime、Controller 和 Compact 提供契约。 |
| —（根层） | `session_controller` | `codeagent-plugin-session-controller` | V2 queue 的登记、查询、撤销，以及 `prompt_async`、`abort` 与只读 `status`、`history`、`children` 会话控制路由；`children` 按会话服务枚举下级会话，经 `SubagentMetadataService`（subagent 发布，按请求解析）判定子代理并取 `parentID`，经 `SessionMetaService` 取 `firstPrompt`，响应保持 `SessionArray` 契约；同一 crate 另有独立代次的 `session-prompt-history` 组件承载输入历史（`history.jsonl`），以及仅在 `--inspector <port>` 时启动的回环 inspector 页面宿主和内部 network 页面（订阅模型请求前置 Waterfall 与 LLM 事件） |


合并到同一 L2 的组件保留职责模块：会话包含 `sessions/turn_storage/storage`；Agent Runtime 包含 `agent_loop/application/effects/recovery`；后台任务包含 `background/scheduler`；SDK 接入包含 `edge/events/notifications/sse_event_bus`（SSE 事件总线：汇聚、per-session 积压、回放与两条事件流端点的流适配）；授权包含 `gateway/approval`；隔离包含 `executor/worker_host/wasm_host`。组件 Cordis 类型仍用于兼容现有装配，描述符和工厂统一归属父 L2，不再用多个 crate 冒充一个 L2。

`model-access` 从模型实现中抽出真实的 Provider 服务发布。`runtime-diagnostics` 承接 Primary Watch。`plugin-framework` 承接内建插件装配及反序清理。`core-primitives` 承接装配接纳与排空，并在装配开始时按宿主给定的启动方式发布进程级启动上下文 `LaunchContextService`。`fs` 发布本地文件系统服务 `codeagent.fs`，提供有界读和原子条件写。`storage` 接收调用方给出的本地路径和表声明，在 SQLite、JSONL、普通文件三个后端内分别提供顺序控制、持久化确认与一致性恢复，不决定业务目录和业务数据模型。与 
s 相同，它由 core-bootstrap 在可写服务启动时挂载，可信调用方通过 LocalService::storage() 取得 StorageService。`cli-integration` 承接命令分类，`cli_serve_commands` 承接 `serve` 命令的注册、参数校验和对宿主启动端口的调用。`debug-sessions` 当前只提供受作用域和代次约束的只读运行快照。完整调试会话业务仍需后续实现。现有五个企业 MVP 暂留 Core，发布隔离尚未完成。[Core 实现导览](codeagent-architecture.md#内置文件系统)

每个已交付 L2 导出 `PLUGIN_ID`、`DESCRIPTOR`、`Factory`、`Activation`。工厂委托 Cordis 准备/挂载，返回显式停用句柄。组件类型检查用于发现错误装配，不是授权或验签机制；Context 和实现选择由可信 bootstrap 控制。稳定 Service 名、持久 ID 和消息格式保持兼容。

## 契约与依赖

| 内容 | 所有者 | 边界 |
|---|---|---|
| 跨插件 DTO、错误、Trait、数据不变量 | `core-contracts` | 由业务负责人共同演进，不包含业务算法及资源代次 |
| 持久事件 | `core-domain-events` | 数据契约；与进程内 Event 分开 |
| 类型化 Service 槽与内部传输端口 | `core-runtime-services`、CodeAgentContracts 中各单元的 `<名称>-contracts` crate，以及本仓业务插件的 `crates/core/contracts/<插件>-contracts/`（如 `subprocess-contracts`） | 接口句柄，不持有生产实现类型 |
| HTTP 请求、响应、原始事件 | `core-wire` | serde/serde_json 用于序列化，schemars 用于从 DTO 导出 OpenAPI；兼容输入在输出时转换为规范 envelope |
| 客户端通信、游标与重连策略 | `clients/agent-client-sdk/rust` | 消费公开 HTTP 协议；不能依赖内部 Service 或插件 |
| Worker 跨进程协议 | `external-wire` 与根 `contracts/proto` | 当前 Worker 协议；不代表外部生态适配器已实现 |
| Cordis 运行时与插件开发门面 | `CodeAgent-Cordis` | 独立工程；本仓通过默认分支的 git 依赖使用 `cordis-rs` 与 `cordis-plugin-sdk`，不修改其源码，也不复制实现 |

```mermaid
flowchart TD
  App[apps/server] --> Bootstrap[core-bootstrap]
  Bootstrap --> Plugins[plugins/L1/L2]
  Bootstrap --> Services[core-runtime-services 与各单元契约 crate]
  Plugins --> Services
  Plugins --> Contracts[core-contracts / core-domain-events]
  Plugins --> SDK[cordis-plugin-sdk]
  SDK --> Cordis[cordis-rs]
  Plugins --> Common[common 通用机制]
  Services --> Contracts
  Services --> Cordis
  Client[消费端] --> PublicSDK[codeagent-sdk]
  PublicSDK --> Wire[core-wire]
```

普通、构建和平台专属生产依赖禁止插件之间引用具体实现，现有例外由 `scripts/check_plugin_boundaries.py` 逐个登记：审批插件依赖权限插件、工具套件依赖 `tool_runtime`，以及任何插件为调用 `WorkspaceService` 而依赖 `workspace_management`（该插件按设计把协议保留在自己的实现包内）。同一 L2 内部通过模块协作。公共层不能反向依赖插件或 bootstrap。Cordis（独立工程）不能依赖 CodeAgent。本仓插件只经 `cordis-plugin-sdk` 使用框架，`bootstrap`、`core-runtime-services` 和 `apps/server` 的测试可直接使用 `cordis-rs`。客户端不能依赖内部 Service、插件、运行实现或 Cordis。组合根可引用具体构造器，真实集成测试可使用实现的 dev-dependencies。

`check_plugin_boundaries.py` 将外部 Git 依赖限定为 CodeAgent-Cordis 的框架包与 CodeAgentContracts 的契约包。根 `Cargo.toml` 跟随两仓默认分支，`Cargo.lock` 固定当前构建使用的提交。路径依赖不得离开工作区。

## 生命周期与测试

业务实现按职责分模块；`src/plugin.rs` 与 `src/plugin/` 集中依赖声明、Service 发布、代次接纳和清理。隔离中的遗留版本可以把该版本的适配器放在 `src/<版本>/plugin/`，业务模块通过同一路径引用。`tests/plugin.rs` 验证真实生命周期，`tests/contract.rs` 验证工厂归属。单元测试位于 `tests/unit/`，通过 cfg/path 访问私有接口。

旧 Service 停止接纳后不会因重挂载而复活；已接纳事务返回实际提交结果。在途任务和 I/O 的许可保留至真实资源释放。维护许可必须来自当前控制器，不能用其他接纳器的许可替换。Edge 的 WebSocket 通过 `ManagedWebSocketUpgrade` 交付 handler 所有权；退役先关闭接纳并等待在途操作，再撤回空闲 handler、释放原始 I/O，不能只关闭 socket 副本后宣称排空。

### ACP 接入

IDE 宿主依赖 `AcpIntegrationService`，为每个连接调用一次 `AcpEndpoint::serve(AcpTransport)`。宿主提供输入和输出流。插件在同一连接上处理 IDE 请求、发送流式更新，也能向 IDE 请求审批并接收答复。替换插件只需实现这个端口，在同一个 Cordis 服务槽发布，并遵守连接取消和退役排空的约定。

默认实现要求宿主提供 `AcpKernelService`，通过它执行会话、模型、MCP、权限和提问操作，并读取 Core 事件。宿主还可以提供斜杠命令执行和子代理消息流。插件退役时会取消连接并请求中止它持有的会话。可运行 `cargo run --locked -p codeagent-core --example acp_stdio -- <数据目录>`，让 IDE 通过标准输入输出连接本地 Core。

### Tool L0 本地 provider

`local-subprocess-executor` 已提供真实 provider。宿主持有唯一 `LocalSubprocessHost`，以有界槽位保存实际进程范围与 I/O 的所有权；代次 Service 只是弱接纳视图，调用方丢弃等待或重新挂载不会遗失旧资源。Windows 保留实际进程身份，普通 Job 计数归零或 EXIT 通知不单独证明释放；成功需成员已退出且相关 I/O 资源和任务完成，未知身份继续保留 owner/槽位并使退役报告失败。Unix 同样验证进程组的实际存活与可观测前提，不仅等待根进程。

操作错误与释放回执分开：`wait/terminate` 的成功证明范围已释放，错误只结算操作；已确认释放仍可返回原操作错误并归还槽位，不能把任意错误都解释为 Unknown。Windows 与真实 Linux 组件套件已验证这些行为；macOS 尚无真实运行证据。依赖 procfs 核验退出时，缺少 NSpid 等观测前提会拒绝确认并报告错误；不能据已验环境宣称所有内核和权限配置都已覆盖。此 provider 的定位是普通工具进程底座，不能替代沙箱隔离。

### HTTP 接口归属

HTTP 路由与处理器归所属插件，不归 bootstrap。插件把处理器放在自己的 `src/http/`，在 `apply` 中从 `HttpServerService` 取得 `HttpRegistrar`，用 `register` 或 `register_contract` 登记 handler：

```rust
registrar.register(ctx, Method::GET, "/api/v2/plugin", list_plugins)?;
```

提供 HTTP 接口的插件同时导出 `HTTP_ROUTES: &[DeclaredRoute]`，为未挂载时仍需对外保留的路由声明方法、路径、插件 ID 和不可用提示。宿主在组装路由前汇总这些声明并交给 `HttpServerService::declare_routes`；没有活动注册时，这些路由返回 503。声明只描述路由，不包含处理器：

```rust
pub const HTTP_ROUTES: &[DeclaredRoute] = &[
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v2/plugin",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "plugin management is not mounted",
    },
];
```

宿主访问中间件在请求到达插件 handler 前完成令牌校验和浏览器 CSRF 检查，并把鉴别结果以 `RequestPrincipal` 写入请求扩展。插件 handler 只读取该结果，例如 `Option<Extension<RequestPrincipal>>`，不再接触令牌；资源级授权由插件自己判断，例如只允许 `RequestPrincipal::Launcher` 的管理操作。未配置任何鉴权的服务把所有请求鉴别为启动器。

独立的 `http_server` 插件持有监听端口和当前代次的动态路由表，为宿主路由和动态插件路由统一装配请求观测、JSON 字符集、panic 错误响应、宿主访问策略及工作目录解析中间件。宿主提供鉴权策略并消费状态码和耗时，用于诊断和遥测。Cordis 在业务插件退役时撤销对应路由。动态 WebSocket 路由使用 HTTP 插件导出的 `ManagedWebSocketUpgrade`，业务插件或 HTTP 服务退役时会取消并等待升级回调释放资源。普通停机会结束 SSE 订阅和动态 WebSocket 回调，并等待已接纳的普通 HTTP 写请求结束。

`bootstrap` 仍保留尚未迁出的宿主路由，包括会话、Turn、审批、模型、凭据与运维接口；业务插件的路由与处理器应随插件交付，不再向组合根添加业务路由。`scripts/check_plugin_boundaries.py` 的 `bootstrap_scope_problems` 对此做棘轮检查：`bootstrap/src` 中的 `/api/` 字符串字面量、`bootstrap/src/lib.rs` 中的 `.route(` 调用，以及 `ServerState`、`LocalService` 的字段数量都不得超过既有基线。迁移完成后应下调基线，不能以提高基线的方式放行新增路由。

把接口从 bootstrap 迁到插件时：

1. 在插件 crate 的 `src/http/` 实现处理器和请求、响应转换，业务逻辑继续调用插件自己的服务或端口。
2. 在插件 `apply` 中按 `HttpServerService` 是否可用取得 `HttpRegistrar` 并登记 handler；HTTP 服务缺席时只发布业务服务，登记失败则让激活失败。
3. 在插件根导出 `HTTP_ROUTES`，为未挂载时仍需保留的路由声明 `DeclaredRoute`；宿主会汇总并登记为 503 fallback。
4. 从 bootstrap 删除对应 handler、路由注册和 `/api/` 字面量；如果迁移的是内置契约，按 OpenAPI 导出规则移除原清单条目。
5. 运行 `python -B scripts/check_plugin_boundaries.py`，确认路由指标没有增长；迁移完成后下调对应基线。

插件可以按 `v2/assets/assets_from_oc_migrate.rs` 的格式定义 `SdkContract` 常量。声明以 `SdkContract::v1(id)` 或 `SdkContract::v2(id)` 指定版本。插件初始化时将它和 HTTP handler 一起注册。

```rust
registrar.register_contract(ctx, sdk_route!(MY_OPERATION), handler)?;
```

`agent_plugin_http` 导出 `SdkContract`、配套类型和 `sdk_route!`。使用旧式 `Contract` 字面量的插件仍可通过 `sdk_route!(V2, MY_OPERATION)` 指定版本。需要在旧式结构体更新语法中复用内置契约时，可写成 `Contract { ..v2::session::SESSION_GET.operation }`。handler 的写法与 `register` 相同，可以只接收 query、只接收 JSON 或不带参数。业务应在契约和 handler 中复用同一组 DTO，注册器不会从函数签名推断或核对正文类型。

构建时，导出器链接宿主包含的插件，从注册点取得版本、方法、路径和契约。public 操作进入对应版本的公开 OpenAPI，v2 internal 操作进入内部文档。每个操作只声明一次：`sdk_route!` 在每个文本调用点都产生一个独立的链接期声明，同一契约在第二个调用点重复展开不会复用先前的声明，导出会以 `duplicate OpenAPI operation` 报错，运行期没有任何征兆；多个注册处需要同一契约时，应由唯一的辅助函数返回展开结果并传递。将内置契约迁至插件时，应移除原清单里的条目。运行时，只有插件实际执行注册后，该 handler 才能处理请求。

#### 通过操作 ID 调用插件

进程内插件用 `register_contract` 注册 JSON 接口后，调用方可继续按 URL 访问，也可通过所在 API 版本的 SDK 按契约的 `id` 调用。例如，工单插件声明 `tickets.get` 对应 `GET /tickets/{id}`，TypeScript 调用方可写：

```ts
import type { Ticket } from "./tickets-contracts.js";

const ticket = await client.call<Ticket>("tickets.get", { path: { id: "123" } });
```

SDK 先向 `GET /api/v2/sdk/operations/tickets.get` 取得 HTTP 方法和路径模板，再向实际路由发请求。v1 使用对应的 v1 前缀。实际请求携带预期操作 ID；在两次请求之间换成另一个操作时，宿主返回 409。插件退役后其 ID 随路由撤销。宿主组装路由时校验已登记的插件契约，此后注册与宿主方法、路径冲突的契约会被拒绝。仅使用 `register` 挂载的自定义路由仍按 URL 调用。内置契约也可按 ID 解析，实际可用性由宿主挂载的业务接口决定。

`path`、`query`、`body` 分别传入，只填当前操作需要的位置。Python 用 `client.call("tickets.get", path={"id": "123"})`，异步用 `await client.call_async(...)`。Rust 用 `client.call::<Ticket>("tickets.get", CallArgs { path: Some(serde_json::to_value(&params)?), ..Default::default() })`，其中 `params` 和 `Ticket` 可以直接引用插件作者发布的契约 crate。SDK 默认不会从远端安装类型。流式事件继续使用订阅接口。

### 特性开关

`configuration_and_feature_flags` 发布 `FeatureFlagSdk`、`OverrideStore`、`AttributeStore` 和 `FeatureRegistry` 四个类型化服务。插件内的 `src/feature_flags/` 负责进程配置、求值及刷新，`src/plugin/feature_flags.rs` 负责 Cordis 装配。业务插件从 Cordis 声明并取得需要的服务。查值依次使用会话级、进程级和 Remote 级内存覆写，再使用宿主注入的可选 provider，最后回退到默认值。覆写由当前插件代次持有。`FeatureRegistry` 为未传入默认值的评估声明兜底值，`get_feature_value` 使用调用方提供的默认值。在同一进程并发服务多个请求时，调用方通过 `get_feature_value_with` 传递当前请求的会话、模型及客户端属性。

进程覆写由 `CODEAGENT3_INTERNAL_FC_OVERRIDES` 提供。宿主注入 provider 时，Core 接纳其预热快照并由 Cordis 代次管理后台首拉和可选轮询。

登录域的账号定向、账号令牌兼容和账号变化后的刷新留待身份域契约就绪后接入。TUI 和无界面客户端的本地开关实例、会话属性采集、启动与退出生命周期及跨进程缓存验收留待后续交付。

企业宿主可在独立工作区固定 FlagHubSDK 发布版本，并通过启动装配注入 provider。项目密钥、后台地址及 FlagHub 缓存由企业接入管理。Core 的构建、测试和锁文件独立于该 SDK。

以下命令覆盖插件生命周期和 Core 启动。

```sh
cargo test --locked -p codeagent-plugin-configuration-and-feature-flags
cargo test --locked -p codeagent-core --test integration feature_flags::
```

SDK 自身的测试在独立仓的固定提交检出中执行 `cargo test --locked`。

## 检查

```powershell
python -B scripts/check_ssot_layout.py
python -B scripts/generate_core_plugin_catalog.py --check
python -B scripts/check_plugin_boundaries.py
python -B scripts/check_test_layout.py
cargo test --workspace --all-targets --locked
cargo run -p codeagent-core --bin codeagent -- --help
```

CI 在构建前强制执行目录、描述符、依赖和测试布局门禁；bot-gate 同时登记这些检查。门禁检查 Cargo 实际成员、元数据、依赖别名、平台依赖、re-export 和自定义目标入口，阻止目录回退及插件越界。
