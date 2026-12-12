# 会话消息标识 UUID v4 任务

## 1. 标识生成与恢复补全

文件与依据见 design.md；沿用当前 worktree 与中文注释约定。

- [x] 1.1 Write tests：追加分配 UUID v4、显式标识原样保留、恢复补全形状、恢复补全幂等、附件条目恢复。
- [x] 1.2 Implement：`ids.rs` 抽出 UUID v4 文本生成，新增 `generate_message_id` 与确定性的 `legacy_message_id`。
- [x] 1.3 Implement：`message_api.rs::complete` 改用 `generate_message_id`，去掉位置枚举与 `view` 参数。
- [x] 1.4 Implement：`lifecycle.rs` 的恢复补全（`restored_entry`、`restore`）改用以会话 ID + 序号派生的 `legacy_message_id`。
- [x] 1.5 Update：`codec.rs` 与相关模块文档中 `msg-{n}` 的口径。
- [x] 1.6 Verify：`openspec validate --strict`、fmt、workspace check、clippy 无新增、crate 测试、测试布局脚本、持久化内容清理审查。
