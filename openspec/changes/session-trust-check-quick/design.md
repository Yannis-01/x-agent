## Context

`workspace_management` 已经提供工作目录信任的查询：`WorkspaceService::is_trusted(directory)`（与 `GET /api/v2/workspaces/trust` 同一实现），信任范围按 Git 仓库根目录确定，状态记录在 `~/.cac.json` 的 `projects[<规范化目录键>].hasTrustDialogAccepted`，父目录受信任时子目录继承。插件边界门禁（`scripts/check_plugin_boundaries.py`）明确允许任何插件依赖 `codeagent-plugin-workspace-management` 调用 Workspace 服务，所以上下文侧直接用这个服务，不需要另造端口实现，也不需要改 `bootstrap`。

现状两处缺口：

- `crates/core/plugins/context-management/session-management/src/codeagent/session_meta_cwd/session_meta_cwd.rs` 的 `set_cwd_locked` 用 `let trusted = true;` 占位，`set_cwd` 的 `trust` 入参被忽略（`_trust`）。`session-controller` 的 `cwd_error` 已经把 `CwdError::NotTrusted` 映射为 HTTP 403，只是永远不产生。
- `crates/core/plugins/context-management/session-management/src/codeagent/session_statusline/session_statusline.rs` 的 `execute` 直接执行 `statusLine.command`；同一份配置也可能来自会话工作目录的项目级 `.cac/settings.json`，而 hooks 在执行用户配置命令之前会先确认工作区受信任。

约束：

- 既有语义：`CwdChange::trusted` 与 `session/cwd_change` 载荷里的 `trusted` 表示「切换后的目录是否受信任」；`trust` 入参表示「调用方是否声明信任目标目录」。
- hooks 契约的既定策略是「缺信任网关不得推断受信任」（`hook-management-contracts` 的 `HookHost::workspace_trusted` 默认返回 `Unavailable` 而不是 `true`）。本次沿用：信任来源缺席或查询失败按「未受信任」处理。
- 日志不得写本机绝对路径；本机路径只出现在响应/事件载荷里。
- 业务组件（`SessionMetaCwd`、`SessionStatusline`）的单元测试不启动 Cordis 运行时，因此信任判定要留在可替换的端口后面；端口的生产实现只是把 `WorkspaceService::is_trusted` 转发出来。

## Goals / Non-Goals

**Goals:**

- `cd` 按 AR-CW-04 拦截未受信任目录：目录校验之后、幂等判定与转录迁移之前判定；未受信任且 `trust=false` 返回 `NotTrusted`（403），不产生任何副作用。
- 状态栏命令只在会话工作目录受信任时执行；未受信任时不启动子进程。
- 信任来源是 `workspace_management` 已发布的 `WorkspaceService`；它缺席或查询失败时装配不失败，两个功能按未受信任处理。
- 不改 `bootstrap`；清理两处 `TODO` 与「恒为 true」的文档口径。

**Non-Goals:**

- 不改 `workspace_management`、权限插件、hooks 与任何 HTTP 路由、wire DTO、OpenAPI 契约。
- 不新增 Cordis Service 槽或契约 crate：信任查询已经由 `WorkspaceService` 提供。
- 不在 `cd` 时写信任状态（信任写入仍归 `workspaces.trust.*`）。
- 不做信任判定缓存：状态栏每次刷新都要反映最新信任状态；`cd` 是低频操作。
- 不把「未受信任」升级成新的响应字段（`StatusLineResponse` 是契约类型，不可改）。

## Decisions

### 文件结构

| 文件 | 职责 | 依据 |
|---|---|---|
| `crates/core/plugins/context-management/session-management/src/codeagent/workspace_trust.rs` | 业务端口 `DirectoryTrust`、`TrustUnavailable`、统一判定辅助 `directory_trusted`，以及 `impl DirectoryTrust for WorkspaceService`（转发 `is_trusted`） | specs/session-workspace-trust/spec.md |
| `.../src/codeagent/mod.rs` | 导出新模块 | 同上 |
| `.../src/codeagent/session_meta_cwd/session_meta_cwd.rs` | `cd` 的信任判定（AR-CW-04）、`trusted` 如实回填、模块文档 | 同上 |
| `.../src/codeagent/session_statusline/session_statusline.rs` | 状态栏命令执行前的信任判定 | 同上 |
| `.../src/plugin/codeagent/session_meta_cwd.rs`、`.../session_statusline.rs` | `inject` 声明 `optional::<WorkspaceService>()`，`apply` 把服务快照适配成端口 | 同上 |
| `.../Cargo.toml` | 新增 `codeagent-plugin-workspace-management` 依赖（插件边界门禁允许）与 `codeagent-plugin-storage` 开发依赖（装配测试挂真实 workspace 服务） | 同上 |
| `.../tests/{plugin,unit,support}/**` | 装配测试挂真实 `workspace_management` + 存储 + 假 HTTP 服务；单元测试用端口替身 | 同上 |
| `crates/core/contracts/context-management-contracts/src/session/session-meta-cwd/{api.rs,types.rs}` | 只更新文档注释，传输类型与端点不变 | 同上 |

### 端口与「失败关闭」

业务组件只认识 `DirectoryTrust`：

```text
trait DirectoryTrust { fn is_trusted(&self, &Path) -> BoxFuture<Result<bool, TrustUnavailable>> }
```

唯一的实现是把 `WorkspaceService::is_trusted` 的 `Result` 映射成端口错误，不重复实现查询逻辑（信任范围、Git 根回溯、继承都在工作区服务里）。这样做的原因只有一个：`SessionMetaCwd` 与 `SessionStatusline` 的单元测试不启动运行时，端口是它们替换信任来源的唯一接缝。

判定统一走辅助函数：`Some(trust)` 查询成功用其结论；返回错误记 warn 并判未受信任；端口缺席记 debug 并判未受信任。之所以不把「来源缺席」当受信任：`workspace_management` 是可失败挂载的可选插件，如果缺席就推断受信任，等于把「可信」建立在一次装配失败上；反过来，缺席时的用户仍有显式通道（`cd` 带 `trust=true`；状态栏可先写信任状态）。

### 装配（不改 bootstrap）

两个插件都在 `inject` 里声明 `optional::<WorkspaceService>()`，在 `apply` 里 `service_snapshot::<WorkspaceService>()` 取当前代次的实例并 `Arc::clone` 成端口。Cordis 对可选依赖的语义正是「后发布的服务会让消费方重启」：

- `session-meta-cwd` 在 `mount_context` 中早于 `workspace_management` 挂载，首次 `apply` 时信任来源缺席（按未受信任处理）；`WorkspaceService` 发布后框架重启该插件，第二次 `apply` 拿到实例。
- `session-statusline` 晚于 `workspace_management` 挂载，首次 `apply` 就能拿到实例。

因此不需要在 `bootstrap` 里手工接线，也不需要调整挂载顺序。`workspace_management` 缺席或已退役时 `service_snapshot` 失败，端口为 `None`，两个功能按未受信任处理。

### `cd` 的判定位置与 `trusted` 口径

判定放在 `validate_cd_target` 之后、会话当前目录查询与幂等判定之前：

- 幂等分支（目标即当前目录）也要给出 `trusted`，只能先算；
- 未受信任时不 flush、不迁移、不改 `change_cwd`、不写 session-meta、不发事件，所以放在所有副作用之前；
- 会话不存在（404）与目录非法（400）的诊断优先级不变：目录校验仍先于信任判定。

`trusted` 取「信任存储的真实判定」，不取「是否被拦下」：端口缺席或未受信任时用 `trust=true` 强行切换，结果与事件里的 `trusted` 是 `false`。这样 `session/cwd_change` 的订阅方（例如将来按信任状态决定是否加载项目级 hooks/MCP 的组件）拿到的是事实，而不是调用方的声明；调用方若要把目录登记为受信任，应调 `workspaces.trust.update`，之后 `cd` 自然得到 `trusted=true`。

### 状态栏的判定位置

判定放在读到 `statusLine` 配置之后、启动子进程之前：没有配置命令时不产生信任查询（状态栏每次刷新都会调用端点，避免无谓的磁盘读与 Git 根回溯）。未受信任时返回「未执行」形状（`succeeded=false`、`output`/`command` 均省略），与「没有配置命令」「没有子进程执行器」的响应一致；原因只能进日志（warn，`reason=untrusted_workspace`），契约响应没有承载原因的位置。

## Test Design

期望值在写测试前锁定，均取字面量：

| 用例 | 输入 | 期望 |
|---|---|---|
| `cd` 到未受信任目录且未声明 | 信任端口：目标目录 `false`；`trust=false` | `Err(CwdError::NotTrusted(to))`；`flush` 0 次、`relocate` 0 次、会话目录仍为 `from`、session-meta 无写入、事件 0 条 |
| `cd` 到未受信任目录但声明信任 | 同上；`trust=true` | `Ok`；`change.trusted == false`；`change.directory == to`；事件 1 条且 `payload.trusted == false` |
| `cd` 到已受信任目录且未声明 | 信任端口：目标目录 `true`；`trust=false` | `Ok`；`change.trusted == true`；事件 1 条且 `payload.trusted == true` |
| 信任查询失败 | 端口返回 `TrustUnavailable("workspace service unavailable")`；`trust=false` | `Err(CwdError::NotTrusted(to))`，无副作用 |
| 端口缺席 | 不注入端口；`trust=false` | `Err(CwdError::NotTrusted(to))`，无副作用 |
| 状态栏未受信任 | 配置 `statusLine.command = "printf hi"`；真实 workspace 服务的会话目录未登记信任 | 端点 200，响应体 `{"succeeded": false}`（无 `output`、无 `command`）；子进程替身收到 0 个规格 |
| 状态栏受信任 | 同上；目录经 `WorkspaceService::set_trust` 登记信任 | 200，`{"output":"hi","succeeded":true,"command":"printf hi"}`；1 个规格，`cwd` 为会话目录 |
| 装配 | 不挂 `workspace_management` | 两个插件仍 `Active`（`cd` 需 `trust=true`、状态栏不执行） |

## 横切约定

- 生产代码不用 `unwrap`/`expect`/`panic!`；端口错误只经 `Result` 传播。
- 日志 target 沿用既有常量（`codeagent_session_meta_cwd`、`codeagent_session_statusline`）；只记结论与原因类别，不记路径。
- 测试布局遵循 `scripts/check_test_layout.py`：单元测试在 `tests/unit/`，装配测试在 `tests/plugin/`，共享替身在 `tests/support/`。
