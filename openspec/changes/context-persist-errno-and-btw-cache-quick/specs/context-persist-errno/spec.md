## ADDED Requirements

### Requirement: 落盘错误按原始 errno 归因

媒体服务的 `MediaError::Io` SHALL 携带可选原始 OS errno（`std::io::Error::raw_os_error()`）；落盘回执 SHALL 先按 errno 码判定 `failure_stage` / `errno` / `retryable`，只有拿不到 errno 时才回退错误文本启发式。归因规则 SHALL 留在落盘回执层（`PersistToolResultError`），契约只搬运错误码，不复制 `stage` / `retryable` / 用户消息。errno 的取值 SHALL 按平台解释（POSIX 与 Win32 码不同），调用方不得硬编码跨平台数值。错误文本与日志 SHALL 不含本机绝对路径。

#### Scenario: 磁盘写满

- **WHEN** 媒体写入因空间不足失败（POSIX `ENOSPC`）
- **THEN** 落盘回执的 `errno` 为 `ENOSPC`，`retryable` 为 `false`

#### Scenario: 只读文件系统

- **WHEN** 媒体写入因只读文件系统失败（POSIX `EROFS`）
- **THEN** 落盘回执的 `errno` 为 `EROFS`，`retryable` 为 `false`

#### Scenario: 权限不足

- **WHEN** 媒体写入因权限不足失败（POSIX `EACCES`）
- **THEN** 落盘回执的 `errno` 为 `EACCES`，`retryable` 为 `true`

#### Scenario: 未知 errno 不按文本猜

- **WHEN** `MediaError::Io` 带了一个未映射的 errno，即使文本里含 `no space left on device`
- **THEN** 落盘回执的 `errno` 为空，`retryable` 为 `true`

#### Scenario: 没有 errno 时回退文本

- **WHEN** `MediaError::Io` 没有 errno，文本为 `no space left on device`
- **THEN** 落盘回执的 `errno` 为 `ENOSPC`，`retryable` 为 `false`

### Requirement: 旁路提问会话级缓存

旁路提问 SHALL 在同一会话内缓存最近一次成功问答：同一问题重复提交 SHALL 返回上次完整响应，SHALL NOT 组装请求快照、SHALL NOT 再次发起模型请求；同一会话换了问题 SHALL 用新结果覆盖该会话条目（等价于 `prepare_btw_call` 的清缓存）。缓存 SHALL 为进程内、插件代次内状态；设计未定义 TTL 与容量，实现 SHALL NOT 引入。

#### Scenario: 连续两次相同提问

- **WHEN** 同一会话连续两次提交相同问题
- **THEN** 只发生一次模型分发，两次返回的回复文本相同

#### Scenario: 换问题后重新分发

- **WHEN** 同一会话先问 A、再问 B
- **THEN** 两次都发起模型分发，缓存条目被 B 覆盖

#### Scenario: 没问过的问题不命中

- **WHEN** 会话首次提交某个问题
- **THEN** 缓存不命中，正常发起模型分发

### Requirement: 设计未定义的自留项不实现

`context-attachments` 的自留项 SHALL 只实现设计已定义产出形态的项（`date_change`、`token_usage`）。`budget_usd`、`changed_files`、`critical_system_reminder` 在设计里只有名称或属于其它链路，SHALL NOT 产出附件，SHALL NOT 新增规则表或价格配置；代码注释 SHALL 写明各自的设计依据与未实现原因。

#### Scenario: 三项不产出附件

- **WHEN** 主线程轮次起点触发一次附件收集
- **THEN** 只产出 `date_change` 与（开关打开时的）`token_usage`，不出现 `budget_usd`、`changed_files`、`critical_system_reminder` 附件
