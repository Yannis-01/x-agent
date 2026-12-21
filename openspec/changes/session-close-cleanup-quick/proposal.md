# 会话关闭与删除时的内存会话状态清理

会话相关内存表在 `session-management` 中已有多处按 `session/next/closed` 清理，但仍有一批组件只增不删或只监听删除事件：`context-persist` 的替换状态、`session-history` 的 effects/checkpoints、`session-revert` 的锁与 pending 标记、`context-btw` 回答缓存、`Context` 的系统提示词覆盖与工具阶段、`session-meta` 的事实索引、标题退避表、目录/分支锁槽位，以及转录层选型/锁表与 JSONL 会话登记。会话正常关闭后这些数据常驻到进程退出；删除一个从未打开的会话只发布 `session/next/deleted`，因此清理必须同时订阅 `session/next/closed` 与 `session/next/deleted`。
