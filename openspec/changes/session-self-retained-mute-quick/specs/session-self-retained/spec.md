## ADDED Requirements

### Requirement: 自留项不含输出用量附件

`context-attachments` 的自留项 SHALL 只产出跨日通知（`date_change`）与上下文用量（`token_usage`）。「最近一次响应的输出用量」（`output_token_usage`）SHALL 不再产出，SHALL 不再登记对应的序列化服务。

#### Scenario: 一轮结束时没有输出用量附件

- **WHEN** 一个会话经过一轮的用户输入提交、轮次开始与轮次结束三个收集时机
- **THEN** 写入会话的附件里没有 `output_token_usage` 条目

#### Scenario: 序列化登记只覆盖两个自留项

- **WHEN** 插件启动时登记自留项的序列化服务
- **THEN** 只登记 `date_change` 与 `token_usage` 两个提供方类型，输出用量类型的附件不再能转换

### Requirement: 跨日通知静音

跨日通知 SHALL 以静音附件（`is_mute` 为真）写入会话：SHALL 不发布 `message/created`，消息接口 SHALL 不返回它，因此界面不渲染这条通知。它 SHALL 仍然落盘，SHALL 仍然进入会话视图与 `/context` 的附件清单，SHALL 仍然在上下文组装时以用户侧文本发给模型。

#### Scenario: 界面看不到跨日通知、模型看得到

- **WHEN** 会话跨日后触发一次收集，通知写入会话
- **THEN** 模型请求里含 `Today's date is now <日期>.`，会话文件里有该附件条目，而消息接口不返回它

#### Scenario: 同一天的跨日通知不重复

- **WHEN** 同一会话的后续收集时机再次触发
- **THEN** 会话里仍只有一条跨日通知，且它仍是静音的
