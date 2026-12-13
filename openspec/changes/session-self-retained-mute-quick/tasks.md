# 自留项收敛任务

## 1. 移除输出用量附件

文件及依据见 design.md 文件结构表；沿用现有工作树与中文注释约定。

- [x] 1.1 Write tests：`usage_attachments_are_injected_once_per_turn_at_turn_start` 断言 `output_token_usage` 的附件条数为 0；`render_cache.rs` 的自留项序列化用例只覆盖 `date_change` 与 `token_usage`，缓存条数相应减一。
- [x] 1.2 Implement：`ContextAttachments::self_retained` 不再产出 `output_token_usage`；删除 `output_token_usage` 提供方函数与 `OutputTokenUsageSerializer`；`register_serializers` 只登记两个序列化服务。
- [x] 1.3 Update：模块与函数文档改为「日期与上下文用量」两项，说明移除原因；`file_backup` 的注释与测试夹具改引用仍存在的 `token_usage`。

## 2. 跨日通知静音

- [x] 2.1 Write tests：`usage_attachments_are_injected_once_per_turn_at_turn_start` 断言写进会话的跨日通知 `head().is_mute` 为真；bootstrap 黑盒用例改为断言跨日通知不出现在消息接口，但仍在模型请求、会话文件与 `/context` 查询里。
- [x] 2.2 Implement：`date_change` 返回 `AttachmentMessage::text(..).with_is_mute(true)`；文档写明「只给模型看，界面不渲染」。
- [x] 2.3 Update：`context_recap` 的噪声表保留 `output_token_usage`（旧转录仍可能含该条目），不随生产方移除。

## 3. 收口

- [x] 3.1 Verify：`openspec validate session-self-retained-mute-quick --strict`、fmt、clippy、目标 crate 编译与测试、bootstrap 黑盒用例，以及持久化内容清理审查。
