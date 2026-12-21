## ADDED Requirements

### Requirement: 会话关闭时清理内存会话状态

收到 `session-management/session/next/closed` 时，session-management 内所有按会话键保存的进程内缓存与状态表 SHALL 移除该会话条目，不得把会话数据保留到进程退出。

#### Scenario: 关闭会话丢弃上下文持久化状态
- **WHEN** 某会话在 `ContextPersist` 中已有替换状态后收到 `session/next/closed`
- **THEN** 该会话的替换状态被移除，后续查询按新会话默认状态处理

#### Scenario: 关闭会话丢弃历史登记与回退标记
- **WHEN** 某会话登记过 effects、checkpoints、revert 锁或 pending 标记后收到 `session/next/closed`
- **THEN** 这些内存条目被移除，重开同一会话不会读到旧标记

### Requirement: 删除未打开会话时同样清理

删除一个尚未打开的会话只会发布 `session-management/session/next/deleted`，不会先发布 `closed`；所有会话级内存状态清理 SHALL 同时订阅 `session/next/deleted`，并在收到时执行与关闭相同的清理。

#### Scenario: 未打开会话删除后清理
- **WHEN** 某会话从未打开但存在内存登记（如创建后删除、索引事实等）并收到 `session/next/deleted`
- **THEN** 该会话在各内存表中的条目被移除，重复事件幂等

### Requirement: 转录层会话登记随关闭与删除释放

转录选型表、锁表、导入未完成标记、待落盘初始化登记以及 JSONL 后端的会话登记与路径缓存 SHALL 在 `closed` 与 `deleted` 时释放该会话条目；JSONL 释放前 SHALL 尽力排空该会话写队列，跨代次幂等回执与删除栅栏 SHALL 保留。

#### Scenario: 关闭后重开仍可写入
- **WHEN** 一个已落盘会话关闭触发清理后再次追加消息
- **THEN** JSONL 后端重新定位会话并正常写入，不丢已落盘内容

#### Scenario: 删除未打开会话清理转录内存登记
- **WHEN** 从未打开的会话收到 `session/next/deleted`
- **THEN** 选型表、锁表与 JSONL 路径缓存中该会话条目被移除
