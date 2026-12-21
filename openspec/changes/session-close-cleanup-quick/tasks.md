# 会话关闭与删除清理任务

## 1. 核心会话状态清理

文件及依据见 design.md 文件结构表；本次用户已授权实施，沿用现有工作树与中文注释约定。

- [x] 1.1 Write tests：覆盖各 `forget_session` 行为与 closed/deleted 事件接线，包含未打开会话直接 deleted 的场景。
- [x] 1.2 Implement：为 context-persist、session-history、session-revert、context-btw、Context、session-meta 事实索引、session-meta-title、session-meta-cwd/gitbranch、compact-range 增加 closed 与 deleted 清理。
- [x] 1.3 Implement：为 transcript 与 transcript-jsonl 增加会话清理并订阅 closed/deleted。
- [x] 1.4 Verify：fmt、clippy、rustdoc、目标 crate 编译与全量测试，以及持久化内容清理审查。
