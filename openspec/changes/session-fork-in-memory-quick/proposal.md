# 会话只存在于内存：分叉与全部创建入口

非持久化会话的能力已经在创建路径上存在：`CreateSessionParams.disable_persistence` 为真时，会话不写转录、不可恢复、不可导出，只活在注册表里。但**生产代码里没有任何入口能把它打开**（`session-controller` 硬编码 `false`，`true` 只出现在测试），`fork_session` 也没有对应开关：`ForkOptions` 只有 `mode / agent_id / at_anchor / custom_title / full`，实现是「读源转录 → 写新转录文件 → 按恢复链登记」，**必然落盘**。

这条缺口已经以 TODO 的形式记账在 `agent-coordination`：静默 fork 的「不留痕」与 `ephemeral` 一次性形态都因为「`ForkOptions` 没有 `disable_persistence`，而该类型在外部契约仓、本仓不能改」而挂着。

用户要求：`fork_session` 也要有 `disable_persist` 参数，并排查其它可以创建会话的接口，让「会话只存在于内存」在所有创建入口上可选。

## 变更

1. 契约仓（CodeAgentContracts）：`ForkOptions` 新增 `disable_persistence: bool`，`ForkOutcome.path` 改为 `Option<PathBuf>`（不落盘时为 `None`），`core-wire` 的 `session.fork` 请求体新增可选 `disablePersistence`。
2. 本仓实现不落盘分叉：不写任何转录文件，把源会话的可达视图重放进新会话的内存消息日志，按「无转录的条目」登记并发布 `session/created`。
3. 放开创建入口：`POST /session`（`disablePersistence`）、`POST /session/{id}/fork`、旧端口 `SessionForkApi`、扩展 sidecar SDK 的 `create` / `session.fork`。

## 影响

- 契约仓与 Core 的改动是串行的：Core 的锁文件必须刷新到含新字段的契约默认分支提交后才能交给 CI。
- 不落盘分叉只复制模型视图（压缩后的可达消息），`full` 对它无意义、`Branch` 被拒绝；这类会话不出现在会话列表与转录摘要里，父会话派生关系只留在注册表。
- 不改数据库结构、不改事件形状；新增请求字段全部可选，旧客户端行为不变。
