## Purpose

规定会话工作目录信任判断在上下文侧的两个接入点：`cd` 切换工作目录，以及状态栏命令的执行。信任状态取自 `workspace_management` 发布的 `WorkspaceService`（业务层经 `DirectoryTrust` 端口使用），它缺席或查询失败一律按「未受信任」处理。

## ADDED Requirements

### Requirement: `cd` requires explicit trust for an untrusted directory

`cd`（`SessionMetaCwdApi::set_cwd`）SHALL 在目录校验之后、幂等判定与任何副作用（转录 flush、转录迁移、`change_cwd`、session-meta 写入、`session/cwd_change` 事件）之前判定目标目录是否已受信任。目标目录未受信任且调用方未声明 `trust=true` 时 SHALL 返回 `CwdError::NotTrusted(目标目录)`，且不得产生上述任何副作用；`session-controller` 已把该错误映射为 HTTP 403。

#### Scenario: Untrusted directory without a declaration
- **WHEN** 目标目录存在但未受信任，请求体不带 `trust` 或 `trust=false`
- **THEN** 返回 `CwdError::NotTrusted(目标目录)`；会话工作目录保持原值；转录未 flush、未迁移；session-meta 无写入；没有 `session/cwd_change` 事件

#### Scenario: Trusted directory without a declaration
- **WHEN** 目标目录已受信任，请求体不带 `trust`
- **THEN** 切换成功；`CwdChange::trusted` 为 `true`；发布一次 `session/cwd_change`，载荷 `trusted` 为 `true`

### Requirement: Declaring trust lets the switch proceed and reports the real state

目标目录未受信任但调用方声明 `trust=true` 时，`cd` SHALL 允许切换。结果 `CwdChange::trusted` 与 `session/cwd_change` 载荷里的 `trusted` SHALL 取信任查询的真实结论（此时为 `false`），不得因为调用方声明而改写为 `true`。`cd` SHALL NOT 写信任状态。

#### Scenario: Forced switch into an untrusted directory
- **WHEN** 目标目录未受信任，请求体带 `trust=true`
- **THEN** 切换成功；`CwdChange::trusted` 为 `false`；事件载荷 `trusted` 为 `false`；信任状态未被写入

#### Scenario: Idempotent switch to the current directory of an untrusted workspace
- **WHEN** 会话当前目录未受信任，目标目录与当前目录相同，请求体不带 `trust`
- **THEN** 返回 `CwdError::NotTrusted(当前目录)`，不发布事件（幂等成功的前提未被破坏：受信任时仍幂等成功且不发事件）

### Requirement: A missing or failing trust source counts as untrusted

`workspace_management` 没有发布 `WorkspaceService`（未挂载或已退役）、或信任查询返回错误时，`cd` 与状态栏命令 SHALL 按「未受信任」处理，不得推断目录受信任，也不得让装配失败。

#### Scenario: Workspace service unavailable
- **WHEN** `workspace_management` 插件未挂载或已退役，宿主适配器查询失败
- **THEN** `cd` 不带 `trust=true` 返回 `CwdError::NotTrusted`；`cd` 带 `trust=true` 成功且 `trusted` 为 `false`；状态栏命令不执行

#### Scenario: Workspace management not mounted
- **WHEN** 进程没有挂载 `workspace_management`（精简装配或测试）
- **THEN** 两个功能按未受信任处理，装配本身成功

### Requirement: Status bar command runs only in a trusted workspace

`session-statusline` SHALL 在读到 `statusLine` 配置之后、启动子进程之前判定会话工作目录是否受信任。未受信任时 SHALL NOT 启动子进程，端点按「未执行」返回（`succeeded=false`，省略 `output` 与 `command`），并记录一条 warn 日志。已受信任时 SHALL 按原行为执行命令并返回结果。

#### Scenario: Configured command in an untrusted workspace
- **WHEN** 会话工作目录未受信任，项目级配置里有 `statusLine.type = "command"` 与非空 `command`
- **THEN** 端点返回 200 且响应体为 `{"succeeded": false}`；没有子进程被启动

#### Scenario: Configured command in a trusted workspace
- **WHEN** 会话工作目录已受信任且有配置的命令
- **THEN** 命令被启动一次，标准输出作为 `output` 返回，`command` 字段回填实际执行的命令

#### Scenario: No command configured
- **WHEN** 没有 `statusLine` 配置、`type` 不是 `command`、命令为空，或 `disableAllHooks` 为真
- **THEN** 不执行信任查询也不启动子进程，端点返回「未执行」
