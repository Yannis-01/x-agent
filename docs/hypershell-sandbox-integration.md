# hypershell 工具执行沙箱集成说明

> **状态说明（2026-12-11）**：本文记录的是 HyperShell 最初接入时的做法，其中“启动时决定是否启用沙箱”、
> `sandbox.tool_isolation`、`--no-tool-sandbox`、`--sandbox-binary` 和“HyperShell 占据进程创建服务”的做法已经不再使用。
> 现在的做法是：`hypershell` 插件扩展为沙箱执行插件，始终挂载并发布 `codeagent.sandbox.runtime`；
> 是否进沙箱由 `sandbox_orchestration` 插件按沙箱配置在每次调用时决定；进程创建服务始终由本地执行器发布。
> 本文其余内容保留作为历史记录，其中第 1、2、3 节的启动配置和第 6 节的 CLI 逃生参数不再适用。
> 两个演示脚本已移到 `crates/core/plugins/infrastructure/hypershell/tests/support/`，它们仍按旧方式启动，尚未按新做法重新验证。

本文档记录把 hypershell 集成为 CodeAgentCore 工具执行沙箱 provider 的完整改动面、
配置语义、验证方式与已知边界，供评审与跨机器验证使用。配图：

- `docs/hypershell-tool-sandbox-integration.excalidraw` — 插件分层与协议边界（P1/P2）
- `docs/hypershell-sandbox-e2e-flow.excalidraw` — 启动阶段与一次工具调用的端到端路径

## 1. 背景与设计决策

目标：Bash 等工具的子进程执行默认进入 hypershell 沙箱（命名空间隔离 + 策略），
同时保持零配置启动不破、客户可关、企业可钉死。

核心决策：

| 决策 | 内容 |
| --- | --- |
| 协议边界 | hypershell 以独立进程接入（spawn `hypershell serve --stdio` 常驻 daemon + 纯 Rust proto=3 客户端），插件 crate 不依赖 hypershell 源码，满足 `check_plugin_boundaries.py` 的外部依赖约束 |
| 单一接缝 | 不改任何工具代码；占用全仓唯一进程创建服务槽 `codeagent.process.subprocess`（`SubprocessExecutor`），provider 二选一 |
| 进程所有权 | daemon 由 hypershell 插件自持，spawn 刻意不经 `SubprocessExecutorService`（防递归）；生命周期随宿主退休链路 |
| 三态配置 | `tool_isolation: required / preferred / off`（枚举而非 bool），配合 ensure_stricter 只收紧层叠 |
| fail-closed | preferred 且 binary 缺失/握手失败 → 启动报错，不静默降级；File 输出模式未支持前直接拒绝 |
| 无运行时热切换 | provider 选择每次启动时决定，不做运行中换槽，避免半途任务跨 provider 的中间态 |

## 2. 改动清单（本仓）

| 文件 | 改动 |
| --- | --- |
| `crates/core/plugins/infrastructure/hypershell/`（新增） | 插件本体：`plugin.rs` 配置与生命周期、`daemon.rs` spawn+握手（hello/policy.register）、`protocol.rs` proto=3 消息（4 字节大端长度 + UTF-8 JSON）、`executor.rs` `SubprocessExecutor` 实现（job.submit/轮询/capture budget）、`descriptor.rs` 插件清单；`tests/` 单元测试与 `tests/e2e_routing.rs` E2E 路由证明 |
| `crates/core/bootstrap/src/service/runtime_plugins.rs` | 新增 `hypershell_binding(profile, cwd)`：把 `Profile.sandbox` 翻译成 `Option<HypershellConfig>`（off 或 preferred 无 binary → None）；`mount()` 传入 tools 子装配 |
| `crates/core/bootstrap/src/service/runtime_plugins/tools.rs` | `mount()` 增加 sandbox 参数：`Some` → 服务槽发布 `HypershellPlugin`；`None` → 照旧发布 `LocalSubprocessExecutorPlugin`（off 路径行为不变） |
| `crates/core/bootstrap/src/cli.rs` | 裸服务器模式新增 `--no-tool-sandbox` / `--sandbox-binary`（绝对路径校验）；遇 profile `required` 时拒绝关闭并 record_failed_launch(InvalidConfiguration) |
| `crates/core/bootstrap/Cargo.toml` | 增加 `codeagent-plugin-hypershell` 依赖 |
| `crates/core/plugins/infrastructure/configuration-and-feature-flags/src/profile.rs` | trusted 层校验：`required` 必填绝对 binary；`max_in_flight ∈ 1..=127`；`poll_timeout_ms ≤ 1000`；`shutdown_grace_seconds > 0`；ensure_stricter 禁 `required` 降级 |
| `contracts/core-plugins.json`、`crates/core/contracts/core-plugin-catalog/src/lib.rs` | 插件目录登记（脚本重新生成） |
| 根 `Cargo.toml` / `Cargo.lock` | workspace members 增加插件 crate；`[patch."ssh://git@gitcode.com/rit-cac/CodeAgentContracts.git"]` 临时指向本地检出（见 §5） |
| `crates/core/plugins/infrastructure/hypershell/tests/support/` | Linux Bash 演示和原生 Windows PowerShell 自动验收（见 §4） |
| `docs/hypershell-*.excalidraw`（新增） | 架构与端到端流程图 |

## 3. 配置面

profile YAML（`codeagent serve --settings <yaml>` 加载）：

```yaml
sandbox:
  tool_isolation: preferred   # required / preferred / off
  binary: /abs/path/hypershell
  # policy_profile: agent-tools   # 可选，daemon 策略模板
  max_in_flight: 64          # 1..=127（daemon 注册表 ~128 硬上限）
  poll_timeout_ms: 200       # ≤ 1000
  shutdown_grace_seconds: 10
```

三态语义：

| 状态 | 行为 |
| --- | --- |
| `off` | 回 local-subprocess-executor，与现状零差异 |
| `preferred`（无 binary） | 未使能，零配置默认启动不破 |
| `preferred` + binary | 走沙箱；CLI `--no-tool-sandbox` 可关 |
| `required` + binary | 走沙箱且钉死：CLI `--no-tool-sandbox` 拒启（"tool isolation is pinned to required by the profile layer"），profile 层叠只收紧 |

沙箱启动失败（binary 缺失、握手失败）= 宿主启动失败，不静默降级。

## 4. 验证方式

### 4.1 自动化：E2E 路由测试

```sh
HYPERSHELL_BIN=/path/to/hypershell \
  cargo test -p codeagent-plugin-hypershell --test e2e_routing -- --ignored
```

生产同型装配（ToolRuntime + ShellExecutor + Bash 前台工具，SubprocessExecutor
换 hypershell provider），断言工具进程 mnt ns ≠ 宿主、输出正常、四层退休干净
（含 daemon 退出确认）。实测 0.04s 通过。

### 4.2 Linux 手工演示

```sh
HYPERSHELL_BIN=/path/to/hypershell \
  bash crates/core/plugins/infrastructure/hypershell/tests/support/run-sandbox-demo.sh
# 可选：PORT=8899。省略时由系统分配端口
```

启动后依次输入 `apiBaseUrl`、`apiKey`、`mainModel`。密钥输入时隐藏。脚本先向
`/chat/completions` 发送一条简短请求，模型预检通过后才启动 `codeagent serve`。
随后创建会话、发送提示词、自动批准 Bash 权限请求，并打印工具和宿主的挂载命名空间供比较。
每次运行使用独立的 `tmp/hypershell-demo/linux-*/` 目录。退出时先向本次 CodeAgent 实例
请求正常关停。超时时只向已核对身份的 CodeAgent 和它启动的 Hypershell 发送终止信号。

实测记录（2026-12-09/10，glm-5.3 + bigmodel v4）：

```
宿主（对照组）:  mnt:[4026531841]
工具进程输出:    mnt:[4026532537] / mnt:[4026532489]（两次运行）
权限门:          command=readlink /proc/self/ns/mnt  dangerouslyDisableSandbox=False
```

工具输出 mnt ns 与宿主不同，证明 Bash 工具调用经服务槽路由进了 hypershell 沙箱。

### 4.3 原生 Windows 自动验收

在 Windows 上构建 CodeAgent 和 Hypershell Windows CLI。Hypershell 需要使用其
`crates/hypershell-backend-windows/Cargo.toml` 并启用 `cli` 特性。下面的命令在
CodeAgentCore 根目录运行。

```powershell
.\crates\core\plugins\infrastructure\hypershell\tests\support\run-sandbox-demo.ps1
```

脚本兼容 Windows PowerShell 5.1。启动后依次输入 `apiBaseUrl`、`apiKey`、`mainModel`。
例如 GLM 可填写 `https://open.bigmodel.cn/api/paas/v4` 和 `glm-5.3`。密钥输入时隐藏，
仅在启动时通过环境传给 CodeAgent 进程。脚本先向模型的 `/chat/completions` 发送一条
简短请求，有效回复后才启动 CodeAgent。

默认从同级 `hypershell` 检出查找 Windows release 二进制，也可用 `-HypershellBin`
或 `HYPERSHELL_BIN` 指定路径。端口默认由系统分配。

脚本用 `required` 和 `windows-tool-execution` 启动 CodeAgent，再让 GLM 发起
PowerShell 工具调用。如出现权限请求，只对本次会话中与测试命令完全匹配的请求批准一次。
只有工作区文件内容匹配、工具结果确认工作区外测试文件访问被拒绝时才输出 `PASS`。
使用 PowerShell 的 `-File` 参数运行时，失败返回非零退出码。每次的配置、日志和验收记录
保存在 `tmp/hypershell-demo/windows-*/`。

### 4.4 性能与容量基准（本机实测）

| 指标 | 值 |
| --- | --- |
| 常驻稳态往返 | 7.78 ms/job |
| 全新 daemon 单次往返 | 9.6 ms |
| CLI 一次性执行 | 29 ms |
| daemon RSS 空闲/稳态 | 4864 / 15104 kB（1000 job 后 ~35MB 高水位，不再增长） |
| 任务注册表上限 | ~128（第 129 个提交返回 registry_full） |

## 5. 跨仓依赖（验证者必读）

`SandboxProfile` / `ToolIsolationMode` 定义在 CodeAgentContracts 仓
`configuration-and-feature-flags-contracts/src/config/profile.rs`，尚待跨仓 PR
合入。合入前本仓根 `Cargo.toml` 用 `[patch]` 指向本地检出联调（AGENTS.md
约定）：

```toml
[patch."ssh://git@gitcode.com/rit-cac/CodeAgentContracts.git"]
configuration-and-feature-flags-contracts = { path = "../CodeAgentContracts-local/crates/configuration-and-feature-flags-contracts" }
```

在其他机器验证时需要：

1. 检出 CodeAgentContracts 到本仓同级目录 `CodeAgentContracts-local`，
   并应用 SandboxProfile 改动（diff 可在源机器
   `git -C CodeAgentContracts-local diff` 导出）；
2. 或调整 `[patch]` 路径指向你自己的检出位置。

跨仓 PR 合入后删除 `[patch]` 段并 `cargo update`。

## 6. 已知边界与后续缺口

| 项 | 现状 | 计划 |
| --- | --- | --- |
| File 输出模式 | fail-closed 拒绝；后台 shell_start 任务在沙箱 provider 下会失败 | hypershell 侧支持 File 模式映射后放开 |
| CLI 逃生 flag | `--no-tool-sandbox`/`--sandbox-binary` 仅裸服务器模式生效；serve 子命令与 headless `-p` 不认（headless 也不带 profile） | 后续统一 CLI 面 |
| 多会话 workspace | 单实例所有 session 共享启动时绑定的一个沙箱 workspace 根；目录在根外的会话任务会被拒绝 | 需要时按 workspace 建 daemon 池 |
| daemon 注册表 | ~128 硬上限，max_in_flight ≤127 | hypershell 侧扩容或池化 |
| 编译期 provider 集合 | local/hypershell 二选一在 tools.rs 硬编码 | P2 演进为 provider 自注册 |

## 7. 提交前门禁

```sh
python3 -B scripts/check_plugin_boundaries.py
python3 -B scripts/check_test_layout.py
cargo check --workspace --all-targets --locked
```
