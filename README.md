# CodeAgent

CodeAgent 是 AI Coding Agent。本仓是它的 Core 代码仓，包含 Agent 内核进程 `codeagent`（Cargo 包名 `codeagent-core`）、平台插件和 Rust SDK。终端客户端在独立的 CodeAgentTUI 仓维护。

系统架构、系统规格和跨模块契约的设计文档在 [CodeAgentDesign](https://atomgit.com/rit-cac/CodeAgentDesign) 维护。本仓的文档面向运行、开发和维护，入口见[文档索引](#文档索引)。

## Core 概览

`codeagent` 运行本机 Agent 后端，桌面包默认启动独立 TUI，Core 服务包无参数时显示帮助并支持用 `serve` 启动服务，由 `core-bootstrap` 完成启动和插件装配。它提供以下能力：

- **会话与 Turn**：创建会话、提交输入、取消和恢复运行。状态保存在数据目录中，重启后可以恢复。
- **模型与工具执行**：访问 OpenAI-compatible 模型端点；工具经工具运行时登记，通过权限与安全检查后执行。
- **接入与事件**：本机回环 HTTP API（v1 与 v2 两个版本），事件经 WebSocket、SSE 或 HTTP 分页接收。客户端断线后先读取会话快照，再从游标处续读。
- **平台插件**：54 个逻辑插件中 47 个已交付，按 8 个业务域组织，另有 1 个不占业务域的根层编排插件，见[插件清单](#插件清单)。
- **动态插件**：签名插件包经宿主核验制品、兼容性和能力后才会被选用。
- **常驻宿主**：Rust SDK 可以在应用首次连接时按需拉起后台宿主，同一数据目录的应用共享该实例。

实现细节见 [Core 实现导览](docs/codeagent-architecture.md)，运行、恢复与发行见[运维与交付](docs/operations-and-delivery.md)。

## 相关仓库

| 仓库 | 内容 | 与本仓的关系 |
|---|---|---|
| [CodeAgentDesign](https://atomgit.com/rit-cac/CodeAgentDesign) | 架构设计、系统规格与跨模块契约的设计文档 | 本仓文档引用其中的设计规格 |
| [CodeAgent-Cordis](https://atomgit.com/rit-cac/CodeAgent-Cordis) | 插件运行内核 `cordis-rs`、插件开发门面 `cordis-plugin-sdk`、动态加载器 `cordis-loader` | 以 git 依赖引入其默认分支 |
| [CodeAgentContracts](https://atomgit.com/rit-cac/CodeAgentContracts) | Agent 核心插件与公共能力的声明、公共传输协议，例如 `core-contracts`、`core-wire` | 以 git 依赖引入其默认分支 |

两个依赖仓库都不固定标签，`Cargo.lock` 记录解析到的提交，`--locked` 构建可以复现。CodeAgentContracts 只包含声明，不包含实现；契约对应的运行行为由本仓的插件或公共实现包提供。

## 仓库结构

```text
CodeAgent/
├── apps/
│   ├── dev/                    # 开发启动器 codeagent-dev-launcher，供 cargo dev 使用
│   └── server/                 # Core 进程入口，产出 codeagent
├── clients/
│   └── agent-client-sdk/rust/  # 供 Rust 应用使用的 codeagent-sdk
├── crates/
│   ├── core/
│   │   ├── bootstrap/          # 运行支撑：启动、插件装配、HTTP 边界与进程关停
│   │   ├── contracts/          # Core 专有契约：core-runtime-services、cmdline-contracts 与业务插件的契约子 crate
│   │   └── plugins/            # 平台插件，按 8 个业务域分目录
│   ├── common/                 # 跨插件共享的实现包，以及 CLI 的两个通用插件 cli-framework、cmdline-host
│   └── compatibility/          # 内核扩展子系统；当前工作区成员只有 external-wire
├── contracts/
│   ├── core-plugins.json       # 逻辑插件清单，目录与 crate 必须与它一致
│   ├── openapi/                # OpenAPI v1 与 v2 的导出结果
│   ├── schemas/                # 公共事件的 JSON Schema
│   └── proto/                  # Worker 等协议的 Protobuf
├── dev                         # Windows 本机开发脚本入口，供 Git Bash 使用
├── dev.cmd                     # 同上，供 PowerShell 使用
├── docs/                       # 仓内文档与插件开发教程
├── examples/plugins/           # 插件示例与教程代码
├── migrations/                 # SQLite 迁移脚本
├── openspec/                   # 变更提案（proposal、design、tasks）
├── profiles/                   # 运行 Profile
├── scripts/                    # 开发、检查与发行脚本
├── tests/                      # 测试目录说明
├── .ci/                        # 仓库构建配置与脚本
├── .github/                    # GitHub 工作流与组合动作
├── AGENTS.md                   # 代码规则
├── Cargo.toml                  # Cargo 工作区成员、共享依赖与构建配置
└── rust-toolchain.toml
```

`crates/common` 下的共享实现包包括本地凭据 `local-credentials`、插件包 `plugin-package`、运行时活动与健康 `runtime-activity`、`runtime-health`，以及插件 HTTP 路由 `plugin-http`。`crates/common/model-management` 下的模型协议共享包为 `agent-codec-openai-chat`、`agent-codec-openai-responses` 和 `agent-model-inference-support`。模型域的 `agent-model-selection-storage` 通过既有主库事务持久化选模和 Turn 模型绑定，目录为 `crates/core/model-management/model-selection-storage`。

## 环境准备

- **Rust 工具链**：`rust-toolchain.toml` 指定 `stable` 通道，并要求安装 `clippy` 和 `rustfmt`。各 crate 使用 Rust 2024 Edition。
- **Python 3.11 或更高版本**：检查脚本和代码生成脚本使用 Python。
- **`protoc`**：编译协议时需要。
- **依赖仓库的读权限**：构建需要读取 CodeAgent-Cordis（SSH 地址）和 CodeAgentContracts。如果本机只有 AtomGit 的 SSH 读权限，按[开发 SOP](docs/development-sop.md) 为契约仓的 HTTPS 地址配置 `insteadOf` 映射。
- **本机构建工具**：需要与 Rust target 匹配的编译工具链。

仓库通过 [`.cargo/config.toml`](.cargo/config.toml) 从阿里云镜像下载 crates.io 依赖。Git 依赖仍从各自的仓库拉取。Cargo 按源分别缓存依赖，首次使用该镜像时，在仓库根目录运行 `cargo fetch --locked`，再使用离线构建。

首次检出或契约变更后，先导出 OpenAPI 并生成 Rust SDK：

```powershell
python -B scripts/export_openapi.py
python -B scripts/generate_rust_sdk.py --from-source
```

## 快速开始

以下命令都在仓库根目录执行。

### 验证环境

```powershell
cargo run --locked -p codeagent-plugin-tutorial --example hello
```

示例正常退出并打印 `Hello, CodeAgent!`，说明工具链和依赖仓库的访问权限已就绪。首次构建使用 `--locked`，依赖缓存到本地之后才使用 `--offline`。

需要隔离一次性 Cargo 检查时，可以使用以下入口。命令结束或通过 Ctrl+C 取消时，构建目录随任务回收。macOS 和 Linux 上也处理 SIGTERM。日常构建通过 `cargo build` 复用工作区缓存。

```sh
python3 -B scripts/cargo_task.py check --locked -p codeagent-core
```

Rust SDK 打包复用工作区的 Cargo 编译缓存。公开版和完整版的出包文件在临时目录中待验证，验证通过后发布到 `--out-dir`，暂存目录随任务回收。Cargo 在共享编译目录中按包版本管理验证用的解包源码。

### 用开发脚本启动本机服务

开发脚本只在 Windows 上运行。Git Bash 终端使用 `./dev`，PowerShell 终端使用 `./dev.cmd`。

```text
./dev          # 离线增量构建，然后启动本机服务
./dev token    # 显示客户端使用的访问令牌
./dev build    # 只构建，不启动
./dev online   # 新增依赖后，允许联网下载并启动
```

服务在终端前台运行，按 Ctrl+C 停止。修改 Rust 源码后，需要停止服务并重新执行 `./dev`，服务不会自动热更新。

在另一个终端执行 `./dev token`，用输出的令牌连接本机 API。脚本使用 `%LOCALAPPDATA%/CodeAgentCore` 中已有的数据，访问令牌保存在 `.vscode/.local/server.env`，该目录已被 Git 忽略。

启动前先停止占用 8765 端口或使用同一数据目录的其他实例。

### 手动启动服务

手动启动适合调试，也可以指定独立的端口和数据目录。服务需要环境变量 `CODEAGENT_BEARER_TOKEN` 提供访问令牌，客户端连接时使用同一个令牌。

```powershell
$env:CODEAGENT_BEARER_TOKEN = [Guid]::NewGuid().ToString('N')
cargo run --locked -p codeagent-core --bin codeagent -- `
  --data-dir ./tmp/dev-instance `
  --bind 127.0.0.1:18765
```

| 参数 | 含义 |
|---|---|
| `--data-dir <目录>` | 保存 SQLite、会话和运行状态等数据 |
| `--bind <IP:端口>` | 监听的回环地址与端口，本例为 `127.0.0.1:18765` |
| `--windows-client-credentials` | 可选。为本次地址在系统凭据库中写入短期设备令牌，之后客户端可以不设 `CODEAGENT_BEARER_TOKEN` |

### 连接模型

默认的启动命令只启动服务。模型问答需要一个已启动的本机 OpenAI-compatible 模型端点，在启动参数中追加：

```text
--model-address <回环地址:端口> --model <模型标识>
```

模型端点需要 Bearer 凭据时，通过环境变量 `CODEAGENT_MODEL_TOKEN` 提供。端点支持约定的 SSE 流式协议和用量回执时，再追加 `--model-streaming true`。`--model-address` 只接受回环地址。

### 使用客户端

在另一个终端中，用已从可信启动环境取得的 Bearer 令牌查询前面启动的服务。

```powershell
Invoke-RestMethod -Uri 'http://127.0.0.1:18765/api/v1/status' `
  -Headers @{ Authorization = "Bearer $env:CODEAGENT_BEARER_TOKEN" }
```

Rust 应用可以使用 [codeagent-sdk](clients/agent-client-sdk/rust/README.md)。终端交互使用[独立桌面包](docs/operations-and-delivery.md#独立-tui-安装包)，用 `--server-url http://127.0.0.1:18765` 连接已有服务。

## 开发与验证

### 常用命令

在仓库根目录运行 `cargo build`、`cargo check` 或 `cargo test` 时，默认选择 `apps/server`。改动单个插件时，先用 `-p` 检查该包。需要启动服务时再构建完整入口。全工作区检查需显式加 `--workspace`。

```powershell
cargo check --locked -p codeagent-plugin-tool-ask-user
cargo check --workspace --all-targets --locked # 编译检查，覆盖全部目标
cargo test --workspace --all-targets --locked  # 运行整个工作区的测试
cargo test --locked -p codeagent-plugin-tool-runtime --test plugin
cargo fmt --all -- --check
```

### 调试信息与构建体积

`dev` 和继承它的 `test` 默认只生成行号表，保留源码位置和调试断言，减少库文件及增量缓存的占用。调试器需要查看局部变量时，使用下面的完整调试配置。通过 `cargo dev` 启动时，可给该进程设置 `CARGO_PROFILE_DEV_DEBUG=2`，让子构建也使用完整调试信息。

`--release` 默认剥离 `codeagent-core` 包的符号，崩溃回溯可能缺少函数名。需要保留符号时使用下面的第二条命令。切换配置会触发重编，旧缓存可能继续占用磁盘。

```powershell
cargo build --locked --config profile.dev.debug=2
cargo build --locked --release --config profile.release.package.codeagent-core.strip=false
```

### 提交前门禁

涉及 Rust 代码的修改，提交前依次运行以下检查，前一条通过后再运行下一条：

```powershell
python -B scripts/check_ssot_layout.py
python -B scripts/generate_core_plugin_catalog.py --check
python -B scripts/check_plugin_boundaries.py
python -B scripts/check_test_layout.py
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --all-targets --locked
```

四个 Python 脚本依次检查：插件目录与清单一致、插件目录数据与清单同步、依赖方向没有越过边界、测试文件布局符合约定。

修改公共契约时，还要运行对应的专项测试，命令见[开发指南第 5 节](docs/developer-guide.md#5-当前怎样验证)。Worker、WASI 和容器专项需要各自的环境，不在普通工作区测试的覆盖范围内。

### 测试布局

测试文件统一放在各 crate 根目录的 `tests/` 下，与 `src/` 同级。

| 位置 | 内容 |
|---|---|
| `<crate>/tests/unit/` | 单元测试，按源模块的相对路径组织 |
| `<crate>/tests/plugin.rs` | 插件生命周期测试：激活、停用和代次 |
| `<crate>/tests/contract.rs` | 契约测试 |
| `<crate>/tests/support/`、`tests/fixtures/` | 共享辅助模块与夹具 |
| `apps/server/tests/` | 服务进程的集成测试 |
| `contracts/schemas/tests/`、`contracts/proto/tests/` | JSON Schema 与 Protobuf 的契约测试 |

`src/` 目录内不放置测试文件和内联测试用例。布局由 `scripts/check_test_layout.py` 检查，完整约定见[工程质量](docs/engineering-quality.md)。

### 持续集成

仓库有两套构建配置：

- `.ci/ci.yml` 是仓库构建配置。合并请求和推送时先运行布局、插件清单与依赖边界检查，再构建 Release（Windows x86_64；Linux x86_64 和 Linux ARM64 在推送和手动触发时构建）。合并请求还会运行 BotGate 和 BotMetric 质量检查。
- `.github/workflows/` 下是 GitHub 工作流，覆盖格式检查、工作区构建、契约、原生 Worker、容器集成、发布构建，以及容量、恢复演练和发布兼容性等专项。

## 开发插件

### 目录与入口

业务插件放在 `crates/core/plugins/<业务域>/<插件>/`，每个已交付的逻辑插件对应一个 crate。插件的 Cordis 适配入口统一是 `src/plugin.rs`，生命周期实现、类型化 Service 的发布和代次控制集中在这个模块，较大的适配可以拆到 `src/plugin/` 下。插件入口通过 crate 根重新导出公共类型。

插件只依赖 `cordis-plugin-sdk`。`bootstrap`、`core-runtime-services` 和 `apps/server` 的测试可以直接使用 `cordis-rs`。

### 契约放在哪里

| 契约 | 位置 |
|---|---|
| Agent 核心插件与公共能力的领域端口、Service 槽和事件语义 | CodeAgentContracts 中各单元的 `<名称>-contracts` crate |
| 公共传输 DTO 与公共协议源文件 | CodeAgentContracts 的 `core-wire`、`core-wire` 对应的 JSON Schema 与 Protobuf |
| 业务插件的端口、Service 槽和传输 DTO | 本仓 `crates/core/contracts/<插件>-contracts/`，由该插件的实现和直接消费方依赖 |
| 依赖 Core 自身 crate 或传输运行时的 Service 槽 | 本仓 `crates/core/contracts/core-runtime-services/` |

契约归属按依赖方向判定：核心插件与公共能力消费或实现的契约进入 CodeAgentContracts，只由业务插件提供和消费的契约归该插件的契约子 crate。

### 插件清单

`contracts/core-plugins.json` 登记全部逻辑插件。新增、改名或移动插件时同步修改清单，`generate_core_plugin_catalog.py --check` 和 `check_ssot_layout.py` 会核对清单与目录、crate 是否一致。

| 业务域 | 已交付的逻辑插件 | 预留的逻辑插件 |
|---|---|---|
| `context-management` | `session_management`、`memory_management` | `context_assembly` |
| `model-management` | `model_providers`、`model_access`、`model_custom`、`model_selection`、`cac_llm` | 无 |
| `tools-and-extensions` | `tool_runtime`、`tool_fs`、`tool_fs_search`、`tool_shell`、`tool_ask_user`、`slash_command`、`command_management`、`skill_management`、`skill_tool`、`extension_context`、`extension_management`、`hook_management`、`subagent_management` | `ecosystem_compatibility` |
| `execution-and-scheduling` | `agent_runtime`、`background_jobs`、`execution_plans` | `task_management`、`agent_coordination` |
| `interfaces-and-services` | `sdk_integration`、`cli_integration`、`cli_flag_commands`、`http_server`、`cli_plugin_commands`、`cli_serve_commands`、`cli_headless_commands`、`cli_tui_commands` | `acp_integration` |
| `agent-permissions-and-security` | `authorization_and_approval`、`security_checks`、`permission`、`permission_approval` | 无 |
| `infrastructure` | `configuration_and_feature_flags`、`updates_and_operations`、`plugin_framework`、`core_primitives`、`sandbox_isolation`、`runtime_diagnostics`、`debug_sessions`、`identity_and_credentials`、`fs`、`storage`、`local_subprocess_executor` | `kia_checks` |
| `observability` | `observability_service` | 无 |
| —（根层） | `session_controller` | 无 |

`session_controller` 是面向宿主的编排插件，直接位于 `crates/core/plugins/` 下，不占业务域。预留的逻辑插件只保留了 ID 和端口契约，没有实现 crate。

### 教程与示例

[插件开发教程](docs/plugin-development/index.md)按主题讲解 Cordis 基础、第一个工具、插件配置、事件、模型适配、会话、后台任务与子代理、发布。配套的示例代码在 `examples/plugins/`，分为生命周期、工具、HTTP 路由和 agent 四个模块，都可以从仓库根目录直接运行。

## 文档索引

| 文档 | 内容 |
|---|---|
| [开发指南](docs/developer-guide.md) | 代码归属、Cordis 接入、本地运行与调试、验证 |
| [功能开发 SOP](docs/development-sop.md) | 需求、实现、检查与交付的步骤 |
| [本地开发与调试](docs/local-development.md) | 开发脚本与产品命令行的用法 |
| [Core 目录、插件与依赖边界](docs/plugin-boundaries.md) | 目录划分、插件清单与依赖方向 |
| [Core 实现导览](docs/codeagent-architecture.md) | 进程入口、客户端与事件、插件宿主、内置文件系统 |
| [运维与交付](docs/operations-and-delivery.md) | 本机部署、持久化与恢复、系统服务、可观测性、发布 |
| [工程质量](docs/engineering-quality.md) | 质量要求与测试布局 |
| [产品 CLI 框架](docs/cli-framework.md) | CLI 命令注册与执行 |
| [权限相关代码阅读指引](docs/permission-framework.md) · [独立审批插件](docs/approval-plugin.md) | 权限与审批的实现 |
| [模型调用接入指南](docs/model-inference-usage.md) | 模型调用的接入方式 |
| [SSE 事件总线详设](docs/sse-event-bus.md) | 事件总线的实现与恢复协议 |
| [日志最佳实践](docs/logging-best-practices.md) | 日志级别、内容与敏感信息约束 |
| [插件开发教程](docs/plugin-development/index.md) | 从 Cordis 基础到插件发布 |
| [Tool L0 代码学习手册](docs/tool-l0-learning-manual.md) | 工具运行时与工具插件的代码导览 |

## 变更流程与仓库约定

- `openspec/changes/` 保存变更提案（proposal、design、tasks），用来记录设计演进的过程和结论。
- 合并请求按 `.gitcode/PULL_REQUEST_TEMPLATE.md` 填写自测与验证、潜在影响和关联信息，交付步骤见[功能开发 SOP](docs/development-sop.md)。
- 代码规则在 [AGENTS.md](AGENTS.md)，包括外部 Git 依赖的引入方式、Cordis 插件模块的组织方式、Rust 测试布局、日志约束和任务收尾时的清理要求。
- Cordis 框架自身的文档随框架仓库维护：[Rust Cordis 教程](https://atomgit.com/rit-cac/CodeAgent-Cordis/blob/master/docs/rust-cordis-tutorial.md)和 [Rust Cordis API 参考](https://atomgit.com/rit-cac/CodeAgent-Cordis/blob/master/docs/rust-cordis-api/index.html)。
