## ADDED Requirements

### Requirement: 新写入消息分配 UUID v4 标识

`session` 插件在调用方没有给出消息 `id` 时 SHALL 分配 UUID v4 文本（版本 4、变体 RFC 4122），MUST NOT 再产生 `msg-{n}` 形状的标识。同一批写入的多条空 `id` 消息 SHALL 各自得到不同的 UUID v4；调用方显式给出的 `id` MUST 原样保留。

#### Scenario: 追加空标识消息
- **WHEN** 调用方追加一条 `id` 为空的消息
- **THEN** 视图里该消息的 `id` 是可被解析的 UUID v4，且与回执 `uuid` 之外的其它消息标识都不相同

#### Scenario: 同一批多条空标识
- **WHEN** 一次插入包含两条 `id` 为空的消息
- **THEN** 两条消息各自得到不同的 UUID v4

#### Scenario: 显式标识
- **WHEN** 调用方给出的 `id` 不是 UUID 形状（例如模型回复 ID）
- **THEN** 该值原样保留，不被改写

### Requirement: 恢复补全确定性的 UUID v4 标识

恢复转录时，记录里没有消息标识的消息（旧转录、没有 `messageId` 的历史附件/扩展条目）SHALL 补上由会话 ID 与消息记录序号派生的 UUID v4 文本。同一份转录每次恢复 MUST 得到相同的标识；同一会话内不同记录 MUST 得到不同标识。带 `messageId` 的条目 MUST 沿用落盘标识。

#### Scenario: 旧转录恢复
- **WHEN** 打开一个消息条目没有 `id` 的会话
- **THEN** 视图里每条消息的 `id` 都是 UUID v4

#### Scenario: 恢复幂等
- **WHEN** 同一会话关闭后再次打开
- **THEN** 同一条消息的 `id` 与上次恢复一致

#### Scenario: 附件条目恢复
- **WHEN** 恢复 `type=attachment` 的条目
- **THEN** 该消息的 `id` 是 UUID v4，且不与同会话其它消息重号
