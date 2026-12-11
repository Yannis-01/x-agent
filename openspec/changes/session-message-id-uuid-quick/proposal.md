# 会话消息标识改为 UUID v4

`session` 插件在调用方没有给出消息标识时，自己按视图位置分配 `msg-{n}`（`msg-1`、`msg-2`……）。这种标识既有可读的业务含义（位置），又只在单次恢复内稳定：恢复时会按记录顺序重新编号，同一条消息在不同恢复里可能拿到不同数字，且与用户可见的其他标识（会话 ID、条目 uuid、附件 ID）都不是同一种形状。

本次把**自动生成**的消息标识改为 UUID v4：新写入的消息取注入随机源产生的新 UUID v4；历史转录里没有标识的条目（旧转录、`type=attachment` 条目）在恢复时按「会话 ID + 视图位置」派生出确定性的 UUID v4，同一份转录每次恢复得到同一个标识。

消息标识的契约类型是 `MessageId(String)`（外部契约仓 `context-management-external-contracts`），本次不改契约、不改传输字段，只改生成口径。

## 范围

- 只改 `crates/core/plugins/context-management/session-management` 的标识生成与恢复补全，以及对应测试与注释。
- 不改 `agent-runtime` 的回复标识回退（`msg_<毫秒>_<序号>`，模型调用未给出标识时的独立 ID 空间）、不改 `agent-coordination` 团队邮箱标识（`msg-<seq>-<uuid>`）——它们属于执行与调度域，且不是 `msg-{n}` 形状。
