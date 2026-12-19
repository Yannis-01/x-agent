# 设计

## Context

两处设计已定义、实现缺失的能力：

1. **落盘错误归因**：`详细设计-内核-上下文-上下文管理.md` §3.1.6.3 异常场景表与 AR-TP-P03 规定，工具结果落盘失败返回 `PersistToolResultError { stage, errno }`，`stage ∈ {serialize, mkdir, write_file}`；`errno ∈ {ENOSPC, EMFILE, EROFS}` 标记 `retryable=false`，其余（瞬时 EACCES 等）`retryable=true`；`errno` 到用户消息的映射见同节表格（ENOENT/EACCES/ENOSPC/EROFS/EMFILE/EEXIST）。遥测事件 `tool_result.storage.persist.failed` 携带 `errorKind(errno|failureStage|unknown)`（同文档遥测表）。AR-TP-P05/§3303 补充 ENOENT 容忍（30 天 cleanup 并发删除竞态）。
   现状：`MediaError::Io` 只带折叠后的类别文本，`errno` 只能按文本猜；文本一旦换语言或换平台措辞就归因错。

2. **旁路提问缓存**：`系统设计-内核-上下文-会话-会话操作与辅助.md` §`sr.session-btw.side-question` 用例场景图把 `prepare_btw_call(question)` 标注为「校验 / 计数 / 清缓存」，`sr.session-btw.side-question.006` 规定「组件重挂载（消费方界面布局切换）→ 同一问题重复渲染 → 同一问题的响应被同步恢复，不重发请求」。
   现状：端点无状态，同一问题重复提交会重复调模型、重复计费。

## Goals / Non-Goals

目标：

1. 媒体落盘失败把原始 OS errno 带到落盘回执层，归因按码判定；无 errno 时才回退文本。
2. 旁路提问在同一会话内对同一问题恢复上次响应，不重发模型请求；换问题覆盖该会话条目。

非目标（设计没有定义，不猜实现）：

- `budget_usd`：设计只把它列为自留项（收集项归属修正表），仓内无单价数据源、无成本账本 → 不实现，留 NOTE。
- `changed_files`：设计只有名称（同上表），`tracked-files/design.md` 是 TUI `/files` 弹窗的实现设计，不是本附件 → BLOCKED(design)，不实现。
- `critical_system_reminder`：设计只在压缩恢复的「引用聚合」出现（`详细设计-内核-上下文-上下文管理-压缩.md` AR-LLM-R06：降级引用聚合为一条 critical_system_reminder），属 compact 恢复链路，没有独立规则源 → BLOCKED(design)，不实现。
- `sideQuestionCache` 的 TTL / 容量 / 淘汰：设计未定义 → 不引入。

## Decisions

### 文件结构

| 文件 | 职责 | 依据 |
|---|---|---|
| `crates/core/contracts/context-management-contracts/src/session/session-media/types.rs` | `MediaError::Io` 增加 `errno: Option<i32>`，新增 `io` / `io_from` 构造，doc 写清「契约只搬运事实、归因在落盘回执层」与跨平台语义 | 详细设计-内核-上下文-上下文管理.md §3.1.6.3 异常场景 + AR-TP-P03 |
| `.../session-management/src/codeagent/session_media/session_media.rs` | `io_failure` 用 `raw_os_error()` 填 errno；SQLite 与阻塞任务错误不带 errno | 同上（stage/errno 回执） |
| `.../src/codeagent/session_media/path.rs` | `read_dir` 失败按 `raw_os_error()` 填 errno | 同上 |
| `.../src/codeagent/context_persist/media.rs` | 新增 `errno_name_from_code`（按平台映射）；`classify_media_error` 先按码、无码才回退文本；模块文档表更新 | 同上（ENOSPC/EMFILE/EROFS → retryable=false） |
| `.../src/codeagent/context_attachments/self_retained.rs` | 三项未实现自留项的 `NOTE` / `BLOCKED(design)` 说明（不产出） | 收集项归属修正表 + 压缩 AR-LLM-R06 |
| `.../src/codeagent/context_btw/cache.rs` | 会话级旁路缓存（每会话最近一次问答，无 TTL/容量） | 会话操作与辅助 §sr.session-btw.side-question 场景图 + .006 |
| `.../src/codeagent/context_btw/runner.rs` | 两个入口先查缓存；命中记 debug，恢复完整响应 | 同上 |
| `.../tests/unit/codeagent/context_persist/media.rs` | errno 归因单测：ENOSPC / EROFS / EACCES / 未映射码 / 无码回退 | 同上 |
| `.../tests/unit/codeagent/context_btw/cache.rs`、`.../context_btw/tests.rs` | 缓存命中/换问题覆盖/会话隔离；插件级「同一问题只发一次模型请求」 | 同上 |

### 1. errno 归因的分层

设计规定的归因结果是**落盘回执** `PersistToolResultError { stage, errno, retryable }`，不是媒体错误类型。媒体服务是 `std::io::Error` 的唯一观察方（文件写入、目录创建、`read_dir`），上层无法重新探测；因此契约里的 `MediaError::Io` 只**搬运**原始 `raw_os_error()`，`stage` / `retryable` / 用户消息继续由 `context_persist::classify_media_error` 与 `error_message_for_errno` 按设计表判定——契约不复制归因规则，也不把 `PersistToolResultError` 的字段搬进 `MediaError`。

判定顺序：

1. `Io { errno: Some(code) }`：`errno_name_from_code(code)` 命中即按该名字判定 `retryable`；未映射的码按「未知」处理，**不回落文本**（有码就按码）。
2. `Io { errno: None }`：回退 `errno_from_io_message(message)` 文本启发式（SQLite 等非 OS 失败）。
3. 其余变体口径不变（`NotFound → mkdir/ENOENT`、形状非法 → `serialize`、拒绝/未命中 → `write_file`）。

跨平台：同一类别在不同平台取值不同（POSIX `ENOSPC=28`、Win32 `ERROR_DISK_FULL=112`；`13` 在 POSIX 是 `EACCES`、在 Win32 是「数据无效」），映射按 `cfg(unix)` / `cfg(windows)` 分表。

### 2. 旁路提问缓存

- 结构：`SideQuestionCache { entries: HashMap<SessionId, Entry { question, reply }> }`，每会话只保留最近一次问答。
- 命中条件：会话相同、问题（`prepare_question` 去空白后）相同。
- 命中行为：返回上次完整响应（含 `usage`，设计称「响应被同步恢复」），不组装请求快照、不发模型分发；记一条 debug `btw_cache_hit`（只记 `session_id`，不记问题正文与回复）。
- 覆盖：同一会话换了问题即写入新条目（等价于 `prepare_btw_call` 的「清缓存」）。
- 不引入 TTL / 容量 / 淘汰 / LRU：设计未定义；缓存为进程内、插件代次内状态，重启或重挂载即失效。
- 只缓存成功回复：`Err` 不写缓存，避免把一次失败放大成持续失败。

### 3. 三项未实现自留项

`self_retained` 的 TODO 收口为：

- `NOTE(未实现：无单价数据源)` —— `budget_usd`：设计列为自留项，但仓内无计价表与成本账本，填默认价格即伪造。
- `BLOCKED(design)` —— `changed_files`：设计只有名称，无字段/时机/文案定义。
- `BLOCKED(design)` —— `critical_system_reminder`：只存在于压缩恢复的引用聚合（AR-LLM-R06），没有独立规则源。

## Test Design

| 场景 | 输入及字面量期望 | 测试 |
|---|---|---|
| errno 按码归因 | `Io{ errno: Some(ENOSPC 码) }` → `errno=Some("ENOSPC")`、`retryable=false`；EROFS 同；EACCES → `true`；未映射码 → `errno=None`、`retryable=true`（不回落文本） | `unit::codeagent::context_persist::media` |
| 无 errno 回退文本 | `Io{ message: "no space left on device", errno: None }` → `ENOSPC` | 同上 |
| 原始 errno 传递 | `MediaError::io_from(&io::Error::from_raw_os_error(ENOSPC 码))` → 回执 `ENOSPC`；合成错误 → `errno=None` | 同上 |
| 旁路缓存命中 | 同一问题两次 `run_side_question` → 模型分发记录仍为 1 次，回复文本相同 | `unit::codeagent::context_btw::tests` |
| 换问题覆盖 | q1、q1、q2、q2 → 2 次分发 | 同上 |
| 缓存条目语义 | 命中恢复、换问题覆盖、会话隔离、`forget` 只清一个会话 | `unit::codeagent::context_btw::cache` |

## Validation

`openspec validate context-persist-errno-and-btw-cache-quick --strict`；`cargo fmt --check`；`cargo clippy -p codeagent-plugin-session-management -p context-management-contracts@0.1.0 --all-targets`；`cargo check --workspace --all-targets --locked`；`cargo test -p codeagent-plugin-session-management`、`cargo test -p context-management-contracts@0.1.0`；`python -B scripts/check_plugin_boundaries.py`、`check_test_layout.py`；真实 Core 黑盒验证旁路缓存与落盘 errno 归因。
