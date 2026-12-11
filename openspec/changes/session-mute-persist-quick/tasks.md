# 静音标记落盘任务

## 1. 静音标记随转录落盘并恢复

文件及依据见 design.md 文件结构表；本次用户已授权实施，沿用现有工作树与中文注释约定。

- [x] 1.1 Write tests：顶层键名钉桩、往返与 meta 不泄漏、附件类别共存、外部蛇形写法；追加与 op 内联两条路径重开后标记保留。
- [x] 1.2 Implement：`codec::message_entry` 在消息头元数据上写顶层 `isMute`；`codec::restored_head` 经 `entry_is_mute` 读回；`message_meta` 的 `STRUCTURAL` 收录该键。
- [x] 1.3 Update：同步 `message_api` 模块文档与 `codec` 相关注释；确认基线已覆盖的接口过滤不改动。
- [x] 1.4 Verify：fmt、clippy、rustdoc、目标 crate 编译与全量测试，以及持久化内容清理审查。
