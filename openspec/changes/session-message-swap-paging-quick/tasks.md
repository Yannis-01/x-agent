# 会话消息 swap 分页存储与增量重放任务

## 1. 分页存储

- [x] 1.1 增加 `memmap2 0.9`、`rmp-serde 1.3` workspace 依赖与 session-management 依赖。
- [x] 1.2 实现 `message_store`（段编码、mmap 段文件存储、槽位元数据、换出/加载、IO 失败降级）。
- [x] 1.3 单元测试覆盖往返、跨页/超大消息、换出重载、文件数、损坏页、swap 失败降级。

## 2. 槽位视图与操作历史

- [x] 2.1 实现 `ViewLog`：槽位视图、紧凑 `ViewOp` 历史、`Op` 瞬态输入、`position`/`last_position`/`persisted_bounds`/`next_persisted`/`materialize*`。
- [x] 2.2 单元测试覆盖 append/replace/insert/delete/rewind/view_at/失败原子性/dead 页换出/重复 uuid 与 hash 碰撞。

## 3. 会话迁移

- [x] 3.1 registry/lifecycle/message_api 迁移到 `ViewLog` 与分页 store，移除旧 `MessageLog` 与 Arc 消息历史。
- [x] 3.2 冷启动改为流式 batch 重放（branch fallback）、摘要缓存并去掉已登记会话 `get_session` 二次全文件扫描。
- [x] 3.3 验证同进程热路径不触发全量重放，恢复/写入/查询语义与旧实现一致。

## 4. /message 流式输出

- [x] 4.1 concrete Session 槽位快照 + `session_http/messages.rs` chunk writer + 有界 channel 流式 Body。
- [x] 4.2 同 id 合并、父消息游标、tool_result 临时映射、pre-compact fallback 保持输出等价。
- [x] 4.3 单元/HTTP 插件测试覆盖 chunk 等价、非相邻同 id、并发读写、大响应有界流式。

## 5. 生命周期与验证

- [x] 5.1 swap 目录创建/删除/归档/迁移/fork/启动清理与并发/IO 降级测试。
- [x] 5.2 fmt/clippy/doc、单元/集成/插件测试、黑盒 19 checks、100MiB/1GiB dev/release 压测。
- [x] 5.3 整理单 commit 更新 PR !736。
