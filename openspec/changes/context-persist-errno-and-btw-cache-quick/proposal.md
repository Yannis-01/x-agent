# 落盘错误 errno 归因与旁路提问缓存

## Why

两处设计已经定义、实现却缺失或靠猜的能力，按设计文档收口：

- 工具结果落盘失败时，设计要求回执按 `stage` + `errno` 归因、并对 `ENOSPC / EMFILE / EROFS` 标记不可重试（`详细设计-内核-上下文-上下文管理.md` §3.1.6.3 异常场景与 AR-TP-P03），但媒体服务的错误类型只有折叠文本，`errno` 只能按文本猜。
- 旁路提问（`/btw`）设计要求「同一问题的响应被同步恢复，不重发请求」（`系统设计-内核-上下文-会话-会话操作与辅助.md` §`sr.session-btw.side-question.006` 与用例场景图的「prepare 清缓存」），而端点无状态，重复请求会重复调模型。

## What Changes

- **BREAKING（仓内）**：`MediaError::Io(String)` 改为 `Io { message: String, errno: Option<i32> }`，新增 `MediaError::io` / `MediaError::io_from` 构造；媒体写入与目录解析失败用 `std::io::Error::raw_os_error()` 填写。
- `classify_media_error` 改为「有 errno 按码判定（按平台解释 POSIX/Win32 码），没有 errno 才回退文本启发式」；归因仍留在落盘回执层，契约只搬运错误码。
- `context-btw` 增加会话级旁路缓存：同一会话的同一问题直接返回上次结果（不组装快照、不发模型分发），换问题覆盖该会话条目。设计未定义 TTL 与容量，不引入。
- 设计只列出名称、没有定义产出形态的三项自留项**不实现**，把 TODO 收口为 `NOTE` / `BLOCKED(design)`：`budget_usd`（无单价数据源）、`changed_files`（设计缺字段/时机/文案）、`critical_system_reminder`（设计只在压缩恢复的引用聚合里出现）。

## Capabilities

### New Capabilities

- `context-persist-errno`: 工具结果落盘错误的 errno 归因。
- `session-side-question-cache`: 旁路提问的会话级缓存（响应恢复，不重发请求）。

### Modified Capabilities

（无：既有 spec 的要求不变。）

## Impact

- `crates/core/contracts/context-management-contracts/src/session/session-media/types.rs`：`MediaError::Io` 形状与构造。
- `crates/core/plugins/context-management/session-management/src/codeagent/session_media/`：`io_failure`、`resolve_session_dir` 填 errno。
- `crates/core/plugins/context-management/session-management/src/codeagent/context_persist/media.rs`：错误归因改按 errno；模块文档表更新。
- `crates/core/plugins/context-management/session-management/src/codeagent/context_attachments/self_retained.rs`：三项未实现自留项的 NOTE/BLOCKED 说明。
- `crates/core/plugins/context-management/session-management/src/codeagent/context_btw/`：会话级缓存与两个入口的缓存查询。
- 不改数据库结构、不改事件与 HTTP 形状、不改 CodeAgentContracts 外部仓。
