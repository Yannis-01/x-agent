## Context

`SessionApi::session_exists`（`codeagent/session/queries.rs:379`）与 `TranscriptApi::session_exists`（`codeagent/transcript/transcript.rs:633`）已随 !687 合入，语义是「先查进程内注册表，未登记再问转录端口（待落盘 → 主后端持有 → 兼容插槽导入）」。它成本低（每后端只读 1 条、不加载全量转录），但**生产代码零调用者**。

`codeagent/` 目录内的会话操作因此各自拿别的东西当判据，形成四类可复现缺陷（详见 proposal）。本次只做「接线 + 必要的语义收敛」，不改契约、不动 `Cargo.lock`。

约束（来自仓规）：函数不超过 100 行、单文件除注释不超过 1000 行、禁止大量 if 片段、多用表驱动；测试放 `tests/`，不得内联；日志只记流程/触发/错误。

## Decisions

### D1 存在性判据只有一处出口

所有判定走 `Session::session_exists`，不新增平行判据。需要「同进程快路径」的地方（写路径闸门、`compact_auto` 跟踪表）用 `Session::registered()` 短路，命中即存在，不访问转录。

理由：`session_exists` 已经是「内存优先 + 转录兜底」的完整实现；再写一套判定必然与它漂移，这正是当前缺陷的根因。

### D2 写路径：先判后写，判定失败即跳过

`file_backup::record_completion`、`session_meta` 的 detached 准入（`write.rs` 的 `admission` 与 `commit_detached` 复检）在产生任何副作用（建目录、写文件、落库、发事件、登记内存）之前判定会话存在。

- 判定为「不存在」：记一条 debug/warn（说明跳过原因），返回 `Ok`（备份、元数据写入都是尽力而为的旁路，不该把会话操作整个打失败）。
- 判定为「不可用」（转录后端故障）：原样返回错误，不当作不存在。

### D3 创建路径：同 ID 二进制级拒绝

`Session::create` 在 `register` 之前用 `session_exists` 确认 ID 未被占用。已存在 → `already_registered()`（`InvalidInput("session already registered")`）。

例外：`dispose_session_id == Some(requested)` 是「销毁旧会话并复用 ID」的切换场景，跳过一次判定（旧会话正在被销毁）。

理由：现在只查内存注册表，磁盘上已有转录的 ID 会被 `select_candidate` 路由到既有后端并追加**第二条 init**，旧消息、旧标题、旧元数据一起被沿用——既不是幂等也不是拒绝，属于静默数据污染。

### D4 转录层：删除栅栏保持不可逆（审计结论修正）

审计初稿把「`delete_transcript` 先置栅栏、再判存在」列为缺口，理由是对不存在的 ID 会永久封死。
落地时发现这是**有意设计**，并且有回归用例锁住语义（`delete_of_unknown_session_fences_it_without_spawning`：
「栅栏不可逆：之后对该会话的创建与追加都被拒」）。

不可逆栅栏防的是「删除后迟到的写入把转录重建出来」——一旦撤销，删除与并发写入之间的竞态就会
复活已删除的会话。因此**本次不改删除栅栏**，审计里该条作废。

`create_transcripts` 的三分支同理：会话层已经在 `Session::create` 拒绝「磁盘上已有转录」的 ID，
转录后端再做一次存在性检查会造成「会话层 → 转录层」的反向依赖，故不在后端重复实现。

### D5 错误语义：分类标识与诊断正文分开

`compact` 新增 `CompactError::SessionNotFound`，`map_session_error` 不再把 `SessionError::NotFound`
压成 `Engine("SessionNotFound")`。

`CompactionFailure::Failed` 增加 `kind: &'static str` 字段（取 `compact_error_kind` 的稳定标识），
`error` 仍保留 `Debug` 全文。这样传输层与自动压缩按 `kind` 分类，不再对正文做子串匹配，同时
不丢「锚点缺失」这类可诊断原因（既有回归用例断言的就是正文）。

`get_cwd` / `session_data_dir` / `get_session_messages` 保持「未登记即 `NotFound`」的既有契约（调用方靠 `open_session` 恢复），但**不新增**自动 open；把「先猜 NotFound 再 open」的重复补丁收敛为 `compact` 内部的一次显式 `session_exists` 前置判断。

理由：自动 open 会让只读接口产生登记副作用，属于行为扩大；本次只保证「不存在」与「未登记」在错误类型上可区分。

### D6 事件与状态不先于存在性确认

- `compact::request_compaction`：`session_exists` 判定提到 `compact/manual-requested` 与 `compaction/started` 之前。
- `compact_auto`：跟踪条目只在会话存在时创建；`SessionNotFound` 类失败不计入 `consecutive_failures`（不产生「打不开的熔断器」）。

### D7 读路径：空结果不当作存在

`session/display.rs::pre_compact_messages` 读到空记录后复核 `session_exists`，为假返回 `NotFound`。

`session_worktree` / `session_media` 的存在性以 `session_exists` 为准：

- `WorktreeError` 增加 `SessionNotFound` 变体（与会话存在但无工作树的 `NoActiveWorktree` 410 分开），
  `enter_worktree` / `exit_worktree` 入口先判定，不存在一律 404。
- 媒体只增 **HTTP 适配层**的判定（`list_media` / `get_media` 先按会话存在性给 404）：媒体存储以
  文件系统为事实来源，把会话服务塞进存储层会引入「存储依赖会话」的反向耦合。会话服务缺席或
  判定失败时退化为媒体自己的文件系统判据，不把服务故障变成 404。

### D8 会话元数据的 detached 写入复用 `NotActive`

detached 准入在「未登记」分支追加一次 `session_exists` 判定，失败返回既有的
`MetaError::NotActive`（语义：会话不可写，且没有写入任何 `MetadataChanged` 事实）。

不新增 `NotFound` 变体：`MetaError` 的 6 个消费方都是穷尽匹配，新增变体要连带改会话控制器、
goal、agent-team 等域外代码，收益不足以覆盖成本。

## 风险与缓解

- **行为变更风险**：用已存在 ID 调 `create_session` 从「静默续写」变为报错。缓解：`dispose_session_id` 切换场景显式豁免；跑 `cargo test -p codeagent-plugin-session-management` 与黑盒会话创建/恢复。
- **性能**：`session_exists` 每后端只读 1 条事件；写路径闸门先走 `registered()` 快路径，正常路径零额外 I/O。
- **测试覆盖**：新增用例集中在 `tests/unit/`，覆盖「不存在时跳过/拒绝」与「存在时行为不变」两侧。
