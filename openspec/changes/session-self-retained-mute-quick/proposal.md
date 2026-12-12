# 自留项收敛：移除输出用量附件、跨日通知静音

context-attachments 的自留项里有两类「每轮自己产生」的文本附件会以用户发言的形态出现在界面上：

- `output_token_usage`（最近一次响应的输出用量）每轮在轮次起点写一条 `Last response output tokens: N.`。它对模型没有信息增量，对用户却是一条莫名其妙的发言。
- `date_change`（跨日通知）写 `Today's date is now YYYY-MM-DD.`，这份信息只对模型有意义（模型需要知道今天几号），界面渲染它只是噪声。

用户要求：删掉 `output_token_usage` 附件，并把 `date_change` 改成静音（`is_mute: true`），让前端不渲染它。

基线已经具备静音语义：`is_mute` 的消息不发布 `message/created`、`message/removed`，消息接口也不返回它；消息仍按 `is_persist` 落盘、仍在会话视图里、上下文组装时照常发给模型，标记本身随转录落盘（见 `session-mute-persist-quick`）。因此本变更不需要新增机制，只调整自留项的产出与标记。

改动落在 `context-management/session-management` 及 `bootstrap` 黑盒测试；不改 CodeAgentContracts 仓（`output_token_usage` 常量仍在契约里，只是不再有生产方）、不改数据库结构、不改事件形状与接口形状。
