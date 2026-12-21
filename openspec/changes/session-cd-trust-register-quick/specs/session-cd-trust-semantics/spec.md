## ADDED Requirements

### Requirement: `trust=true` 登记目标目录信任并如实报告

`session.cd`（`SessionMetaCwdApi::set_cwd`）在请求体 `trust: true` 且目标目录未受信任时 SHALL 把目标目录登记为受信任（写入全局信任配置），随后继续切换目录；成功响应与 `session/cwd_change` 事件里的 `trusted` SHALL 为 `true`，后续 cd/状态栏命令查询同一目录 SHALL 得到已受信任。

#### Scenario: 未受信任目录带 trust=true
- **WHEN** 会话对未受信任目录发送 `{"directory": "<dir>", "trust": true}`
- **THEN** 返回 200，响应 `trusted` 为 `true`；全局信任状态里目标目录已受信任

#### Scenario: 已受信任目录带 trust=true
- **WHEN** 目标目录已受信任且请求带 `trust: true`
- **THEN** 返回 200 且 `trusted` 为 `true`，不重复写信任状态

### Requirement: 仅显式 `trust=false` 拦截未受信任目录

目标目录未受信任且请求体显式携带 `trust: false` 时，`session.cd` SHALL 返回 HTTP 403，错误码为 `workspace.not_trusted`，且 SHALL NOT flush/迁移转录、改目录、写 session-meta 或发布目录变更事件。

#### Scenario: 未受信任目录带 trust=false
- **WHEN** 会话对未受信任目录发送 `{"directory": "<dir>", "trust": false}`
- **THEN** 返回 403 且 `error.error_code` 为 `workspace.not_trusted`；会话目录、转录与事件均不变

### Requirement: `trust` 缺省不拦截且不写信任

请求体不携带 `trust` 时，`session.cd` SHALL NOT 因目标目录未受信任而拒绝；也不写信任状态；响应与事件里的 `trusted` SHALL 反映信任存储的真实判定（未受信任为 `false`，已受信任为 `true`）。

#### Scenario: 未受信任目录缺省 trust
- **WHEN** 会话对未受信任目录发送 `{"directory": "<dir>"}`
- **THEN** 返回 200，响应 `trusted` 为 `false`；会话目录已切换且未写入信任状态

#### Scenario: 已受信任目录缺省 trust
- **WHEN** 会话对已受信任目录发送 `{"directory": "<dir>"}`
- **THEN** 返回 200，响应 `trusted` 为 `true`

### Requirement: 信任来源缺席或失败时按未受信任处理

信任端口缺席或查询失败时，`cd` SHALL 按目标目录未受信任处理：显式 `trust=false` 返回 403；显式 `trust=true` 放行但登记失败时 `trusted` 如实为 `false`；缺省放行且 `trusted` 为 `false`。装配不得因此失败。

#### Scenario: 缺少 workspace_management
- **WHEN** 宿主未挂载 `workspace_management` 且请求 `trust` 缺省
- **THEN** 切换成功且响应 `trusted` 为 `false`；显式 `trust=false` 时返回 403
