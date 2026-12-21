# 模型事件的客户端交付

## Purpose

定义已绑定会话的模型事件如何呈现给工作区和全局订阅者，让客户端能区分等待重试与执行终止，并让程序化客户端在启用结果消息时只接收可公开内容。

## ADDED Requirements

### Requirement: 绑定会话并统一客户端字段

会话级公开事件 SHALL 仅投递给已绑定会话所属的范围。工作区和全局订阅中的同类事件必须使用一致的业务字段，不得因缺失绑定而扩大投递范围。

#### Scenario: S01 会话绑定与重试提示

- **WHEN** 已绑定和未绑定的会话分别产生模型结果，已绑定会话还报告模型缺失和一次重试
- **THEN** 工作区收到已绑定会话的结果、失效和重试事件。未绑定会话不增加该工作区的记录。

#### Scenario: S02 两种订阅和历史字段

- **WHEN** 两个出口读取模型事件，历史属性含有过期会话字段和额外内部字段
- **THEN** `model.permission.lost`、`model.permission.restored`、`model.catalog.empty` 仅通过 `session_id` 标识绑定会话，`streaming.fallback` 用 `sessionID`。内部模型请求号不写入这三种模型事件。

#### Scenario: S08 会话重新绑定后的延迟事件

- **WHEN** 会话发起请求后关闭，同一标识绑定到新的会话代次，旧请求的结果随后到达
- **THEN** 新会话的事件日志中没有旧请求的结果，工作区订阅和全局订阅都收不到这条旧通知。

### Requirement: 非终态提示与最终错误

客户端 SHALL 能从 `session.error` 区分已经安排的重试和最终失败。一次终态错误只由整轮结算推送一次，流式降级不代表本轮结束。

#### Scenario: S03 重试次数和等待时间

- **WHEN** Core 已安排第 2 次重试，最多重试 4 次，等待 500 毫秒
- **THEN** 收到 `retry=true`、`final=false` 以及正确的重试序号、上限和等待毫秒数。若执行最终失败，终态错误带 `final=true`，模型域不重复推送。

#### Scenario: S04 降级不冒用提示标识

- **WHEN** 流式调用改用整包回复，只有内部模型请求号
- **THEN** 收到 `streaming.fallback` 及对应会话标识和恢复提示，不把内部请求号写为 `promptID`。

### Requirement: 按配置交付调用结果

Core SHALL 在无头模式或交互模式显式开启 `emitSdkMessage` 时，按调用交付 `sdk.message`。消息只包含可公开的结果。

#### Scenario: S05 SDK 消息默认开关

- **WHEN** 交互模式和无头模式均未显式设置开关
- **THEN** 交互模式默认不推送该消息，无头模式启用该消息。

#### Scenario: S06 成功结果筛选

- **WHEN** 已启用结果消息，调用成功且包含文本、思考内容、工具调用和用量
- **THEN** 收到一份 `assistant` 结果，保留文本、工具调用与用量，省略隐藏思考。

#### Scenario: S07 错误脱敏

- **WHEN** 已启用结果消息，调用超时且上游响应带有私有错误细节
- **THEN** 收到 `assistant_error` 及公开错误码，不包含原始响应或凭据。

#### Scenario: S09 配置服务延迟加载

- **WHEN** SDK 事件转换服务和 SSE 总线已启动，随后配置服务就绪
- **THEN** 现有的 SSE 输出转换器继续可用。客户端能订阅全局事件并收到模型目录刷新通知。交互模式下，开关生效前和关闭后均不写入模型结果，重新开启时每次调用只写入一条。

### Requirement: 部署目录沿用 SDK 事件名

Core SHALL 只将部署级目录变化交给全局订阅。SDK 必须在读取时转换内核事件名，保留历史 SDK 记录。私有目录变化不得广播。

#### Scenario: S10 全量更新与显式刷新

- **WHEN** 多个请求刷新同一作用域的目录，协调器将它们合并为一个批次
- **THEN** 成功完成的目录阶段及辅助阶段沿用 `providers.refreshed` 通知，失败阶段不发送完成通知。目录注册表仅在实际变化后发布变更事实。

#### Scenario: S11 单模型变化

- **WHEN** 部署目录单独增加、修改或移除一个模型
- **THEN** SDK 输出 `catalog.model.updated`，属性为 `revision` 和 `model`。通过 `providerID` 和 `id` 标识模型，移除时 `enabled` 为 false。不得附带凭据或追加一次全量变更。
