## ADDED Requirements

### Requirement: 静音标记随转录落盘

转录条目 SHALL 在消息静音时于顶层写出布尔字段 `isMute`，非静音消息 SHALL 不写该键以保持既有转录逐字不变。恢复时 SHALL 按条目顶层 `isMute`（并兼容 `is_mute`）还原 `Message.is_mute`，缺省为非静音。该字段 SHALL 作为已知顶层字段处理，不得进入 `Message.meta`。附件条目与普通信封条目、编辑类写入的内联消息 SHALL 使用同一落盘形态。

#### Scenario: 重开后静音仍生效
- **WHEN** 一条静音消息写入转录后会话关闭并重新打开
- **THEN** 恢复出的消息仍然静音，事件抑制行为与关闭前一致

#### Scenario: 非静音转录不受影响
- **WHEN** 写入一条非静音消息
- **THEN** 条目顶层不含 `isMute`，序列化结果与变更前一致

### Requirement: 静音标记的落盘形态与消息类别无关

附件与扩展条目的顶层 `content`、`subtype`、`messageId` 字段 SHALL 与 `isMute` 共存，静音标记 SHALL 不改变条目类别；旧转录里没有该字段时 SHALL 继续按非静音读取。

#### Scenario: 附件类静音消息
- **WHEN** 一条 `type=attachment` 的静音消息写入转录并重新投影
- **THEN** 条目顶层同时有 `isMute` 与其提供方字段，投影结果仍是附件消息且保持静音

#### Scenario: 兼容外部蛇形写法
- **WHEN** 外部写入的条目顶层带 `is_mute: true`
- **THEN** 投影出的消息为静音，且该字段不进入消息的扩展元数据

### Requirement: 恢复后的静音消息继续按静音处理

消息视图恢复出的静音消息 SHALL 保持 `is_mute` 为真，因此既有的 `message/created`、`message/removed` 事件抑制与消息接口过滤在重启后 SHALL 继续生效；模型上下文 SHALL 照常读取这条消息。

#### Scenario: 重启后接口仍不返回
- **WHEN** 静音消息落盘后会话关闭并重新打开，再读取消息接口
- **THEN** 该消息仍不出现在接口响应里，模型侧仍能在上下文里读到它
