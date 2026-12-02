# Core 目录、插件与依赖边界

SSE 事件总线的职责、发布确认和恢复协议见 [实现详设](sse-event-bus.md)，验收进度见 [交付清单](sse-event-bus-todo.md)。

目录基于 [CodeAgentDesign PR !4](https://gitcode.com/rit-cac/CodeAgentDesign/pull/4)，本轮入口、bootstrap 和教程简化对应 [Design MR !6](https://gitcode.com/rit-cac/CodeAgentDesign/merge_requests/6)，固定修订 `1cc2d3a1ff90bab9c6cfa06e8d2a37202a4b2992`（待设计 MR 合入）。本次只对齐 Core；TUI、企业实现及外部生态运行时的独立仓库和发布制品另开 MR。现有 MVP 保持可运行；下表的 MVP 不代表对应 L2 的目标业务已经全部交付。

## 目录

```text
apps/server/                 # 薄进程入口、可执行文件集成测试
crates/
  core/
    bootstrap/                       # 选择实现、装配、HTTP 路由及关停
      src/runtime.rs                 # 私有 Tokio 初始化、执行与退出支撑
    contracts/
      core-contracts/                # 领域 DTO、错误、端口、逻辑 ID 与预留端口
      core-services/                 # 进程内类型化 Service；含 edge/worker_host 端口
      core-domain-events/            # 持久领域事件，不等于 Cordis 进程内事件
      core-sdk/                      # 公开协议的客户端通信实现
    wire/core-wire/                  # 纯 HTTP / 错误 / 事件传输 DTO
    plugins/<L1>/<L2>/               # 每个已交付 L2 唯一一个 Plugin Crate
  compatibility/
    external-wire/                  # 当前 Worker Protobuf 编译与传输类型
    ecosystem-registry/             # 以下为待实现技术模块的说明，非空 Cargo crate
    sidecar-manager/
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

Cordis 运行时不在本仓：`cordis-rs`、`cordis-plugin-sdk`、`cordis-loader` 及其文档、API 生成链路和分层门禁在独立工程 [CodeAgent-Cordis](https://atomgit.com/rit-cac/CodeAgent-Cordis)。本仓通过根 `Cargo.toml` 的 `[workspace.dependencies]` 以 git 依赖引入前两者，固定到标签 `v0.2.0`，各 crate 写 `workspace = true`；开发者和 CI 需要对 CodeAgent-Cordis 的 SSH 读权限。

`bootstrap/src/runtime.rs` 只负责执行器创建、执行入口与退出，不单独形成 crate。Context、Fiber、Registry、Service、Event 和资源生命周期仍只由 `cordis-rs` 实现。原 `agent-kernel` 的持久 Turn 循环位于 `agent-runtime/src/v1/agent_loop`，由 HTTP 路径使用。

根目录 `contracts/` 保存跨语言 Proto、JSON Schema 和逻辑插件清单；`crates/core/contracts/` 保存 Rust 领域端口、Service 及 SDK。例如，`contracts/schemas/codeagent/v1/client/CreateSession.schema.json` 规定客户端 JSON 请求字段，`core-contracts::SessionCreator` 规定进程内创建会话的 Rust 接口，`core-services::SessionCreateService` 提供 Cordis 服务槽。传输边界负责解析、鉴权并转换为内部命令。

[插件开发教程](plugin-development/index.md)链接到 `examples/plugins/` 中的真实代码；示例继续参与 Workspace 构建与测试。`apps/server` 只是目录名，Cargo package 与发布的二进制名保持兼容。

## L2 与实现

固定设计基线包含 33 个逻辑位置，本仓额外交付平台插件 `http_server` 和 `storage`。合计 29 个平台位置与 6 个企业位置，其中 28 个位置有可运行 MVP，7 个按 SSOT 4.4 仅预留 ID/端口，不创建空实现目录。`contracts/core-plugins.json` 固定逻辑归属和交付状态，`scripts/generate_core_plugin_catalog.py` 生成 Rust 描述符，不能手改生成文件。

产品 CLI 使用 `crates/common/cmdline-host` 和 `crates/common/cli-framework` 两个独立的 L0 插件。它们从各自的 `src/plugin.rs` 导出 Cordis 适配，复用 `crates/core/contracts/cmdline-contracts` 中的公共接口。CodeAgent 的版本和帮助由独立 L2 插件 `cli_flag_commands` 提供。

| L1 | plugin_id | 唯一实现 crate | 当前范围 |
|---|---|---|---|
| `context-management` | `session_management` | `codeagent-plugin-session-management` | MVP |
| `context-management` | `memory_management` | `codeagent-plugin-memory-management` | MVP |
| `context-management` | `context_assembly` | `—` | 仅预留契约 |
| `model-management` | `model_providers` | `codeagent-plugin-model-providers` | MVP，企业仓库拆分待办 |
| `model-management` | `model_access` | `codeagent-plugin-model-access` | MVP，单 Provider 服务发布，企业仓库拆分待办 |
| `model-management` | `cac_llm` | `codeagent-plugin-cac-llm` | MVP，`cac-llm` 运行时挂载与目录装配 |
| `model-management` | `model_custom` | `codeagent-plugin-model-custom` | MVP，自定义接入配置与适配器注册 |
| `model-management` | `model_selection` | `codeagent-plugin-model-selection` | MVP，会话选模与个人默认 |
| `tools-and-extensions` | `tool_execution` | `codeagent-plugin-tool-execution` | MVP |
| `tools-and-extensions` | `extension_management` | `codeagent-plugin-extension-management` | MVP |
| `tools-and-extensions` | `ecosystem_compatibility` | `—` | 仅预留契约 |
| `execution-and-scheduling` | `task_management` | `—` | 仅预留契约 |
| `execution-and-scheduling` | `execution_plans` | `—` | 仅预留契约 |
| `execution-and-scheduling` | `agent_coordination` | `—` | 仅预留契约 |
| `execution-and-scheduling` | `agent_runtime` | `codeagent-plugin-agent-runtime` | 会话调度、对话执行、Turn 检查点与恢复 |
| `execution-and-scheduling` | `background_jobs` | `codeagent-plugin-background-jobs` | MVP |
| `interfaces-and-services` | `http_server` | `codeagent-plugin-http-server` | MVP |
| `interfaces-and-services` | `sdk_integration` | `codeagent-plugin-sdk-integration` | MVP |
| `interfaces-and-services` | `acp_integration` | `—` | 仅预留契约 |
| `interfaces-and-services` | `cli_integration` | `codeagent-plugin-cli-integration` | MVP |
| `interfaces-and-services` | `cli_flag_commands` | `codeagent-plugin-cli-flag-commands` | MVP |
| `agent-permissions-and-security` | `authorization_and_approval` | `codeagent-plugin-authorization-and-approval` | MVP，企业仓库拆分待办 |
| `agent-permissions-and-security` | `security_checks` | `codeagent-plugin-security-checks` | MVP，企业仓库拆分待办 |
| `infrastructure` | `configuration_and_feature_flags` | `codeagent-plugin-configuration-and-feature-flags` | MVP |
| `infrastructure` | `updates_and_operations` | `codeagent-plugin-updates-and-operations` | MVP |
| `infrastructure` | `plugin_framework` | `codeagent-plugin-plugin-framework` | MVP |
| `infrastructure` | `core_primitives` | `codeagent-plugin-core-primitives` | MVP |
| `infrastructure` | `fs` | `codeagent-plugin-fs` | MVP |
| `infrastructure` | `storage` | `codeagent-plugin-storage` | 通过 `StorageService` 提供 SQLite、JSONL 和普通文件基础操作 |
| `infrastructure` | `sandbox_isolation` | `codeagent-plugin-sandbox-isolation` | MVP |
| `infrastructure` | `runtime_diagnostics` | `codeagent-plugin-runtime-diagnostics` | MVP |
| `infrastructure` | `debug_sessions` | `codeagent-plugin-debug-sessions` | MVP |
| `infrastructure` | `identity_and_credentials` | `codeagent-plugin-identity-and-credentials` | MVP，企业仓库拆分待办 |
| `infrastructure` | `kia_checks` | `—` | 仅预留契约 |
| `observability` | `observability_service` | `codeagent-plugin-observability-service` | MVP |

合并到同一 L2 的组件保留职责模块：会话包含 `sessions/turn_storage/storage`；Agent Runtime 包含 `agent_loop/application/effects/recovery`；后台任务包含 `background/scheduler`；SDK 接入包含 `edge/events/notifications/sse_event_bus`（SSE 事件总线：汇聚、per-session 积压、回放与两条事件流端点的流适配）；授权包含 `gateway/approval`；隔离包含 `executor/worker_host/wasm_host`。组件 Cordis 类型仍用于兼容现有装配，描述符和工厂统一归属父 L2，不再用多个 crate 冒充一个 L2。

`model-access` 从模型实现中抽出真实的 Provider 服务发布。`runtime-diagnostics` 承接 Primary Watch。`plugin-framework` 承接内建插件装配及反序清理。`core-primitives` 承接装配接纳与排空。`fs` 发布本地文件系统服务 `codeagent.fs`，提供有界读和原子条件写。`storage` 接收调用方给出的本地路径和表声明，在 SQLite、JSONL、普通文件三个后端内分别提供顺序控制、持久化确认与一致性恢复，不决定业务目录和业务数据模型。`cli-integration` 承接命令分类。`debug-sessions` 当前只提供受作用域和代次约束的只读运行快照。完整调试会话业务仍需后续实现。现有五个企业 MVP 暂留 Core，发布隔离尚未完成。[Core 实现导览](codeagent-architecture.md#内置文件系统)

每个已交付 L2 导出 `PLUGIN_ID`、`DESCRIPTOR`、`Factory`、`Activation`。工厂委托 Cordis 准备/挂载，返回显式停用句柄。组件类型检查用于发现错误装配，不是授权或验签机制；Context 和实现选择由可信 bootstrap 控制。稳定 Service 名、持久 ID 和消息格式保持兼容。

## 契约与依赖

| 内容 | 所有者 | 边界 |
|---|---|---|
| 跨插件 DTO、错误、Trait、数据不变量 | `core-contracts` | 由业务负责人共同演进，不包含业务算法及资源代次 |
| 持久事件 | `core-domain-events` | 数据契约；与进程内 Event 分开 |
| 类型化 Service 槽与内部传输端口 | `core-services` | 接口句柄，不持有生产实现类型 |
| HTTP 请求、响应、原始事件 | `core-wire` | serde/serde_json 用于序列化，schemars 用于从 DTO 导出 OpenAPI；兼容输入在输出时转换为规范 envelope |
| 客户端通信、游标与重连策略 | `core-sdk` | 消费公开 wire；不能依赖内部 Service 或插件 |
| Worker 跨进程协议 | `external-wire` 与根 `contracts/proto` | 当前 Worker 协议；不代表外部生态适配器已实现 |
| Cordis 运行时与插件开发门面 | `CodeAgent-Cordis` | 独立工程；本仓只以固定到 `v0.2.0` 标签的 git 依赖使用 `cordis-rs` 与 `cordis-plugin-sdk`，不修改其源码，也不复制实现 |

```mermaid
flowchart TD
  App[apps/server] --> Bootstrap[core-bootstrap]
  Bootstrap --> Plugins[plugins/L1/L2]
  Bootstrap --> Services[core-services]
  Plugins --> Services
  Plugins --> Contracts[core-contracts / core-domain-events]
  Plugins --> SDK[cordis-plugin-sdk]
  SDK --> Cordis[cordis-rs]
  Plugins --> Common[common 通用机制]
  Services --> Contracts
  Services --> Cordis
  Client[消费端] --> PublicSDK[core-sdk]
  PublicSDK --> Wire[core-wire]
```

普通、构建和平台专属生产依赖禁止插件之间引用具体实现。同一 L2 内部通过模块协作。公共层不能反向依赖插件或 bootstrap。Cordis（独立工程）不能依赖 CodeAgent。本仓插件只经 `cordis-plugin-sdk` 使用框架，`bootstrap`、`core-services` 和 `apps/server` 的测试可直接使用 `cordis-rs`。客户端不能依赖内部 Service、插件、运行实现或 Cordis。组合根可引用具体构造器，真实集成测试可使用实现的 dev-dependencies。`check_plugin_boundaries.py` 将外部 Git 依赖限定为 CodeAgent-Cordis 的框架包，以及供配置与特性开关插件使用的 `codeagent-flaghub-sdk` 团队仓固定标签版本。路径依赖不得离开工作区。

## 生命周期与测试

业务实现按职责分模块；`src/plugin.rs` 与 `src/plugin/` 集中依赖声明、Service 发布、代次接纳和清理。隔离中的遗留版本可以把该版本的适配器放在 `src/<版本>/plugin/`，业务模块通过同一路径引用。`tests/plugin.rs` 验证真实生命周期，`tests/contract.rs` 验证工厂归属。单元测试位于 `tests/unit/`，通过 cfg/path 访问私有接口。

旧 Service 停止接纳后不会因重挂载而复活；已接纳事务返回实际提交结果。在途任务和 I/O 的许可保留至真实资源释放。维护许可必须来自当前控制器，不能用其他接纳器的许可替换。Edge 的 WebSocket 通过 `ManagedWebSocketUpgrade` 交付 handler 所有权；退役先关闭接纳并等待在途操作，再撤回空闲 handler、释放原始 I/O，不能只关闭 socket 副本后宣称排空。

bootstrap 提供内置 HTTP 路由和本地服务鉴权策略，并在宿主完成恢复后发布 SDK ready 消息。
独立的 `http_server` 插件持有监听端口和当前代次的动态路由表，并为内置和动态路由统一装配请求观测、JSON 字符集、panic 错误响应、宿主访问策略及工作目录解析中间件。宿主提供鉴权策略并消费状态码和耗时，用于诊断和遥测。业务插件通过 `HttpRegistrar` 注册接口，Cordis 在业务插件退役时撤销对应路由。动态 WebSocket 路由使用 HTTP 插件导出的 `ManagedWebSocketUpgrade`，业务插件或 HTTP 服务退役时会取消并等待升级回调释放资源。普通停机会结束 SSE 订阅和动态 WebSocket 回调，并等待已接纳的普通 HTTP 写请求结束。

### 特性开关

`configuration_and_feature_flags` 发布 `FeatureFlagSdk`、`OverrideStore`、`AttributeStore` 和 `FeatureRegistry` 四个类型化服务。插件内的 `src/feature_flags/` 负责进程配置、求值及刷新，`src/plugin/feature_flags.rs` 负责 Cordis 装配。业务插件从 Cordis 声明并取得需要的服务。查值依次使用会话覆写、进程覆写、远程配置覆写、FlagHub 本地评估和默认值。`FeatureRegistry` 为未传入默认值的评估声明兜底值，`get_feature_value` 使用调用方提供的默认值。Profile 的 `feature_flags` 映射作为远程配置覆写，并随授权的 Profile 状态响应返回。热更新时显式提交该字段会替换整张映射，提交空映射可清除覆写。已接受的映射跨服务重启保留。在同一进程并发服务多个请求时，调用方通过 `get_feature_value_with` 传递当前请求的会话、模型及客户端属性。

Core 启动时预热 `~/.cac/feature-flag-cache.json`，随后异步拉取。刷新任务归 Cordis 代次管理。`FF_ENABLE_AUTO_REFRESH=true` 开启轮询，默认周期为 5 分钟加一次性固定抖动。宿主读取 `FF_API_BASE_URL`、`FF_SDK_KEY` 和 `CODEAGENT3_INTERNAL_FC_OVERRIDES`。常规 FlagHub 请求先查版本再拉配置。身份与凭据插件通过 `AccountIdentityPlugin::inherited_identity()` 提供启动器传入的初始企业身份，并接受受信任宿主发布的登录、续期和退出事件。身份变更会取消在途拉取，从磁盘缓存重新预热，再以当前身份拉取完整配置。响应在写入内存与磁盘前检查账号代次。OTLP 导出器通过 `DISABLE_NONESSENTIAL_TRAFFIC` 消费评估结果。

TUI 和无界面客户端的本地开关实例、会话属性采集、启动与退出生命周期及跨进程缓存验收留待后续交付。

入口通过 `FlagHubSdk` 绑定独立的团队仓 FlagHubSDK。根 `Cargo.toml` 固定 `ssh://git@gitcode.com/rit-cac/CodeAgent-Flaghub-SDK.git` 的发布标签 `v0.1.4`，`Cargo.lock` 记录标签解析到的提交。升级 SDK 时更新发布标签和锁文件。开发和 CI 使用的 SSH 身份需要对 SDK 仓有读权限。GitHub Actions 可以通过 `FLAGHUB_SSH_KEY` 加载单独的只读密钥。企业登录宿主可在启动服务前取得 `LocalService::account_identity_publisher`，在服务运行期间发布身份变化。与两份详细设计的逐项对照见 [特性开关契约对照](feature-flags-contract-audit.md)。

Profile 管理响应的 Rust DTO 由 `core-wire::profile` 定义，服务端和 SDK 共用这些类型。SDK 继续从原公开路径导出已有的响应类型。

以下命令覆盖插件生命周期、Core 启动和公开 Profile 协议。

```sh
cargo test --locked -p codeagent-plugin-configuration-and-feature-flags
cargo test --locked -p codeagent-core --test feature_flags
cargo test --locked -p codeagent-core --test local_service feature_flag_profile_updates
cargo test --locked -p core-sdk --test transport_contract profile_operator_confirms_the_original_command_and_pins_the_listener
cargo test --locked -p codeagent-core --test model_stream_signals flaghub_configuration_controls_otlp
```

SDK 自身的测试在独立仓的固定提交检出中执行 `cargo test --locked`。

## 检查

```powershell
python -B scripts/check_ssot_layout.py
python -B scripts/generate_core_plugin_catalog.py --check
python -B scripts/check_plugin_boundaries.py
python -B scripts/check_test_layout.py
cargo test --workspace --all-targets --locked
cargo run -p codeagent-core --bin codeagent-core -- --help
```

CI 在构建前强制执行目录、描述符、依赖和测试布局门禁；bot-gate 同时登记这些检查。门禁检查 Cargo 实际成员、元数据、依赖别名、平台依赖、re-export 和自定义目标入口，阻止目录回退及插件越界。
