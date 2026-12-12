## ADDED Requirements

### Requirement: 文件历史事件只在真正变化时发布

`file_history.updated` 是「文件历史发生变化」的变更通知。`file-backup` SHALL 只在文件历史确实发生变化时发布该事件：一次编辑落库成功 SHALL 发布一次并带上所属会话 ID；一次回退真正恢复（或删除、写回）了工作区文件 SHALL 发布一次并带上所属会话 ID。没有任何文件变化的轮内检查点 MUST NOT 发布该事件。

#### Scenario: 无代码修改的轮次收口
- **WHEN** 一个轮次只产出文本、没有 `Edit` / `Write` 工具调用，轮次收口触发轮内检查点
- **THEN** `file-backup` 的检查点成功返回，且不发布 `file_history.updated`

#### Scenario: 轮内检查点重复触发
- **WHEN** 同一会话在一轮里多次触发轮内检查点，且期间没有任何编辑落库
- **THEN** 每次检查点都不发布事件

#### Scenario: 编辑落库
- **WHEN** `Edit` / `Write` 工具完成并成功建立一条文件变更记录
- **THEN** 发布一次 `file_history.updated`，载荷的会话 ID 为该编辑所属会话

#### Scenario: 轮次内先 Edit 后 Write
- **WHEN** 同一轮次内先有一次 `Edit` 落库、随后有一次 `Write` 落库
- **THEN** 每次落库各发布一次 `file_history.updated`，共两次，载荷都带该会话 ID

#### Scenario: 回退成功
- **WHEN** 回退一条未回退的文件变更记录并成功写回或删除目标文件
- **THEN** 发布一次 `file_history.updated`，载荷的会话 ID 为该变更所属会话

#### Scenario: 回退幂等跳过
- **WHEN** 回退一条已经标记为 `reverted` 的记录
- **THEN** 不碰文件、不发布事件，按 `skipped = 1` 返回

### Requirement: 检查点钩子对文件历史是纯空操作

文件历史是逐条落库的持久事实，进程内没有需要收敛的快照状态。`file-backup` 的轮内检查点 SHALL 只记录诊断信息并成功返回，MUST NOT 修改文件历史数据、MUST NOT 发布事件；这一行为与 `session-history` 契约中「无需保存状态的服务可直接返回成功」一致。

#### Scenario: 检查点不改变状态
- **WHEN** 对已有变更记录的会话调用检查点
- **THEN** 变更记录条数、备份文件均不变，且没有事件发布

#### Scenario: 恢复钩子仍为空操作
- **WHEN** 会话恢复触发 `file-backup` 的恢复钩子
- **THEN** 成功返回，不重建也不清除文件历史
