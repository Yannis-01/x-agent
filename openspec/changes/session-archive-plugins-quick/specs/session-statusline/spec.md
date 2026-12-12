## Purpose

规定 `session.statusline` 端点的注册、错误映射、状态简报的数据来源、`statusLine` 配置项与状态栏命令的执行。

## ADDED Requirements

### Requirement: The statusline endpoint is registered on v2

`session-statusline` SHALL 注册 `POST /api/v2/session/{session_id}/statusline`，路径、入参与响应 SHALL 与 `core-openapi` 的 `session.statusline` 定义一致；v1 SHALL 不提供该端点。

#### Scenario: Registered route
- **WHEN** HTTP 服务在场
- **THEN** 存在 `POST /api/v2/session/{session_id}/statusline` 路由，v1 没有对应路由

#### Scenario: HTTP service absent
- **WHEN** HTTP 服务不在场
- **THEN** 插件照常启动，不注册任何路由

### Requirement: Unknown and malformed sessions are rejected

会话不存在时端点 SHALL 返回 404；会话 ID 形状非法时 SHALL 返回 400。

#### Scenario: Unknown session
- **WHEN** 请求的会话不存在
- **THEN** 响应 404

#### Scenario: Malformed session id
- **WHEN** 路径里的会话 ID 不是 UUID 形状
- **THEN** 响应 400

### Requirement: The brief is assembled from other plugins

状态简报 SHALL 按以下来源取值：会话当前模型取自模型选择器，权限模式取自权限插件的查询服务，标题取自会话查询，上下文窗口取自计量服务；服务端取不到且没有来源的字段 SHALL 回退为请求体里的值，仍没有时保持缺省。

#### Scenario: Values provided by other plugins
- **WHEN** 会话标题为 `T`、权限查询服务返回 `plan`、请求体带 `vimMode = "NORMAL"`
- **THEN** 简报的 `session_name` 为 `Some("T")`、`permission_mode` 为 `Some("plan")`、`vim_mode` 为 `Some("NORMAL")`

#### Scenario: No source for a field
- **WHEN** 没有任何服务提供成本统计与额外工作目录，请求体也没有给出
- **THEN** 简报的 `cost` 与 `added_dirs` 为 `None`

### Requirement: The statusLine setting is registered by the plugin

`session-statusline` SHALL 在配置注册表在场时登记 `statusLine` 配置项：对象类型，子字段 `type`（字符串，必填）、`command`（字符串，必填）与 `padding`（数字）。`type` 为 `command` 且 `command` 去掉首尾空白后非空时 SHALL 视为配置了状态栏命令，其余取值 SHALL 按未配置处理，不报错。

#### Scenario: Registration
- **WHEN** 状态栏插件启动且配置注册表在场
- **THEN** 注册表收到拥有者为 `session-statusline` 的声明，字段为上述对象及其三个子字段

#### Scenario: Command is configured
- **WHEN** 生效配置里 `statusLine` 为 `{"type":"command","command":"echo hi","padding":2}`
- **THEN** 解析出命令 `echo hi`，`padding` 为 `2`

#### Scenario: Unusable values
- **WHEN** `statusLine.type` 不是 `command`，或 `command` 去掉首尾空白后为空
- **THEN** 视为未配置状态栏命令

### Requirement: A configured command receives the brief and returns its output

配置了状态栏命令时端点 SHALL 在会话的工作目录下执行它，把状态简报序列化为 JSON 写进标准输入，并注入 `CODEAGENT3_PROJECT_DIR` 与 `CLAUDE_PROJECT_DIR`。执行 SHALL 经子进程执行器进行：Unix 用 `bash -c`，Windows 优先用本机可用的 bash，没有时回退 PowerShell。命令超过 5 秒没有退出时 SHALL 终止它并按失败处理；调用方放弃等待时 SHALL 终止这次调用启动的进程。

退出码为 0 时 `succeeded` SHALL 为 `true`，`output` SHALL 为去掉首尾空白后的标准输出；否则 `succeeded` 为 `false` 且省略 `output`。`command` SHALL 是实际启动过的命令字符串。

#### Scenario: Command succeeds
- **WHEN** 配置的命令输出 `  hi` 并以退出码 0 结束，会话标题为 `T`
- **THEN** 响应 200，`output` 为 `hi`、`succeeded` 为 `true`、`command` 为配置的命令；命令的标准输入解析后 `session_name` 为 `T`，工作目录是会话的工作目录

#### Scenario: Command fails
- **WHEN** 配置的命令以非 0 退出码结束
- **THEN** 响应 200，`succeeded` 为 `false`，省略 `output`，`command` 为配置的命令

#### Scenario: Command does not finish in time
- **WHEN** 配置的命令超过 5 秒没有退出
- **THEN** 命令被终止，响应 200，`succeeded` 为 `false`，省略 `output`，`command` 为配置的命令

### Requirement: No execution reports failure

没有启动状态栏命令时端点 SHALL 返回 200，`succeeded` 为 `false`，并省略 `output` 与 `command`。没有启动命令的情形包括：没有配置状态栏命令、`disableAllHooks` 为 `true`、子进程执行器不在场、找不到可用的 shell。

#### Scenario: Command is not configured
- **WHEN** 对存在的会话调用端点，生效配置里没有 `statusLine`
- **THEN** 响应 200，正文为 `{"succeeded": false}`

#### Scenario: Hooks are disabled
- **WHEN** 生效配置里 `disableAllHooks` 为 `true`，并配置了状态栏命令
- **THEN** 响应 200，正文为 `{"succeeded": false}`，不执行命令

#### Scenario: Subprocess executor absent
- **WHEN** 配置了状态栏命令，但子进程执行器不在场
- **THEN** 响应 200，正文为 `{"succeeded": false}`

### Requirement: Workspace trust is not checked before execution

执行状态栏命令之前 SHALL NOT 等待工作区信任判断；该判断目前没有面向本组件的入口，在代码中以 `TODO(session-statusline)` 标注。

#### Scenario: Project-level command runs without a trust check
- **WHEN** 会话工作目录的项目级设置里配置了 `statusLine`，且该工作区没有被确认受信任
- **THEN** 命令照常执行
