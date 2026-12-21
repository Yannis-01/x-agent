# 会话消息 swap 分页存储与增量重放 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将会话消息视图从“全量内存消息对象 + 克隆响应”改为基于 mmap 分段文件的字节存储、槽位视图与增量重放，使消息正文在内存中只有一份、dead 数据换出到 swap 文件、`/message` 流式输出，并满足设计文档的内存/冷启动/热路径指标。

**Architecture:** `MessageStore` 用 固定大小 swap 段文件 + `memmap2` 映射缓存保存 rmp-serde MessagePack 编码的消息正文，封存段按可配置缓存预算映射与淘汰；`ViewLog` 只保存槽位视图与槽位化的操作历史；会话冷启动用已合入的流式读取契约单次流式重放建立视图与槽位，同进程写入/操作只增量更新槽位；`/message` 对槽位快照逐页解码并流式写出 HTTP chunks。JSONL 仍是唯一原始事件存储，外部 contracts API 不变。

**Tech Stack:** Rust 2024、`memmap2 = "0.9"`、`rmp-serde = "1.3"` MessagePack 编码、axum 流式 Body、futures-util、现有 session-management 测试框架。

**Spec:** `docs/superpowers/specs/2026-12-19-session-message-swap-paging-design.md`

## Global Constraints

- 冷启动允许全量重放；不新增 sidecar checkpoint/index 文件；JSONL 是唯一原始事件存储，冷启动重放只读 JSONL 一次。
- 单进程内任何路径不得触发全量重放；追加、replace/insert/delete/rewind/compact 只增量更新槽位视图与操作历史。
- 使用固定大小段文件（默认 8MiB）+ `memmap2` 映射缓存；每会话缓存预算默认 32MiB（可配置）。
- 内存中消息正文只有一份：视图/操作历史/索引只存槽位元数据；消息正文只存于分页编码字节；仅在请求或模型请求期间临时解码 `Message`，结束即释放。
- 不在当前视图中的消息页显式换出；后续需要时只从 swap 文件加载，不回读 JSONL。
- 不修改 JSONL 格式、会话视图/重放语义、`/message` JSON 结构、外部 contracts API。
- 验收指标按 spec：100MiB 常驻/热路径峰值 RSS ≤150MiB；1GiB ≤300MiB（不含临时模型请求）；1GiB release 冷启动 ≤5s；热 `/message` TTFB ≤200ms 且流式内存有界。
- 遵循仓库文件/测试规则：测试放 `tests/unit/...` 或 `tests/*.rs`；单文件除注释不超过 1000 行，函数不超过 100 行；提交前 `cargo fmt`、`cargo clippy`、`cargo doc` 通过且无新增警告。
- 最终更新 PR !736 前整理为单 commit（包含实现与设计/计划文档），不保留中间提交。
- Windows 本机 cargo 命令前必须 `unset RUSTC_WRAPPER` 并设置 `TMP`/`TEMP` 为 `D:\Files\CodeAgentCore\tmp\test-temp` 后重建该目录。

## Review Focus

- `/message` 中同 `info.id` 的非相邻多条目合并、最后条目取 `info`、最早条目取 `created`、parts 顺序与 tool_result 前向引用在流式分块后必须与旧输出逐字段一致。
- 槽位/操作历史对 replace/insert/delete/rewind/compact、重复 uuid、悬空锚点、`keep_pre_compact` / `keep_dead_branches`、旧 `system` 边界条目的语义必须与现有 `replay` 行为一致。
- mmap 换出/加载/磁盘满/目录不可写/损坏段时必须保持正确读取或按现有读取错误语义处理，不得静默丢消息或破坏视图。
- 冷启动流式重放必须处理旧格式、分支指针、损坏行、空行、无换行尾行、超大行，并且不得在内存留下整份 `EntryRecord` 列表。
- 会话删除/归档/迁移/关闭及进程启动后的 swap 目录清理；已登记会话 `get_session`/hook 回调不得再触发整份转录摘要扫描。

---

### Task 1: 分段消息存储与 mmap 缓存

**Files:**
- Modify: `Cargo.toml`（workspace dependencies 增加 `memmap2`、`rmp-serde`，按现有表格风格）
- Modify: `crates/core/plugins/context-management/session-management/Cargo.toml`
- Create: `crates/core/plugins/context-management/session-management/src/codeagent/session/message_store/mod.rs`
- Create: `crates/core/plugins/context-management/session-management/src/codeagent/session/message_store/page.rs`
- Create: `crates/core/plugins/context-management/session-management/src/codeagent/session/message_store/swap.rs`
- Modify: `crates/core/plugins/context-management/session-management/src/codeagent/session/mod.rs`（声明 `mod message_store;`）
- Test: `crates/core/plugins/context-management/session-management/tests/unit/codeagent/session/message_store/tests.rs`（在 `message_store/mod.rs` 用 `#[cfg(test)] #[path = "..."] mod tests;` 挂接）

**Interfaces:**
- Consumes: 无（独立新模块）。
- Produces:
  - `pub(crate) const PAGE_SIZE_BYTES: usize = 1024 * 1024;`
  - `pub(crate) const DEFAULT_SWAP_RAM_BUDGET_BYTES: usize = 32 * 1024 * 1024;`
  - `pub(crate) type SlotId = u32;`
  - `pub(crate) type PageId = u32;`
  - `pub(crate) enum SlotKind { Transcript, Inline }`
  - `pub(crate) struct SlotFlags(u16)`，方法 `is_persist() -> bool`、`is_mute() -> bool`、`has_tool_use() -> bool`、`has_tool_result() -> bool`
  - `pub(crate) struct SlotMeta { pub page: PageId, pub offset: u32, pub len: u32, pub uuid_hash: u64, pub message_id_hash: u64, pub flags: SlotFlags, pub kind: SlotKind }`（`Copy + Clone + Debug + PartialEq + Eq`）
  - `pub(crate) enum MessageStoreError { Codec(String), SwapIo(String) }`
  - `pub(crate) struct MessageStore`：线程安全（内部 `Mutex` / `Arc`，所有方法 `&self`）
    - `pub fn new(swap_dir: PathBuf, ram_budget: usize) -> Self`
    - `pub fn insert(&self, message: &Message, kind: SlotKind) -> Result<SlotId, MessageStoreError>`
    - `pub fn load(&self, slot: SlotId) -> Result<Message, MessageStoreError>`
    - `pub fn load_many(&self, slots: &[SlotId]) -> Result<Vec<Message>, MessageStoreError>`
    - `pub fn slot_meta(&self, slot: SlotId) -> Option<SlotMeta>`
    - `pub fn slot_count(&self) -> usize`
    - `pub fn page_count(&self) -> usize`
    - `pub fn set_slot_live(&self, slot: SlotId, live: bool) -> Result<(), MessageStoreError>`（页 live 计数归零时换出该页）
    - `pub fn hash_uuid(uuid: &str) -> u64` / `pub fn hash_message_id(id: &str) -> u64`（稳定 FNV-1a 64）
  - segments 模块按实例目录管理段文件与 `Mmap` 缓存

- [ ] **Step 1: 写失败测试** (`tests/unit/codeagent/session/message_store/tests.rs`)

至少包含以下测试名与断言：
- `insert_and_load_roundtrip`：构造 user、assistant（含 usage/thinking/tool_use）、tool result、attachment 消息，`insert` 后 `load` 返回 `Message`，比较 `Debug` 输出/字段一致；`slot_meta` 的 `len`、`offset`、`kind`、`flags`、hash 与消息一致。
- `pages_roll_over_at_page_size`：使用测试构造参数小页大小（例如 128 字节）插入多条消息，断言 `page_count()` 增加、消息仍可全部 `load`；单条大于页的消息独占一页且可加载。
- `cold_page_reloads_from_swap_files`：封页后把该页所有槽位 `set_slot_live(false)`，断言该页已换出（测试辅助方法检查页状态/`swap` 目录文件存在），再 `load` 仍返回原文且页重新变热。
- `swap_dir_failure_keeps_hot_fallback`：构造不可创建 swap 目录的 `MessageStore`（路径指向普通文件），`insert`/`load` 仍成功并保留内存页；不 panic。
- `page_file_count_is_page_order_not_message_order`：插入 100 条小消息、小页大小，断言 `page_count() < slot_count()` 且 swap 目录文件数等于 `page_count()`。
- `corrupt_page_returns_store_error`：把某页 swap 文件写坏/截断后 `load` 返回 `MessageStoreError`（或按测试辅助接口模拟解码失败），不返回错误消息。

- [ ] **Step 2: 运行测试确认失败**

Run:
```bash
unset RUSTC_WRAPPER
TMP='D:\Files\CodeAgentCore\tmp\test-temp' TEMP='D:\Files\CodeAgentCore\tmp\test-temp' \
cargo test -p codeagent-plugin-session-management --lib message_store
```
Expected: 编译失败（`message_store` 模块不存在）。

- [ ] **Step 3: 实现分页消息存储**

实现要点：
- `page.rs`：`PageBytes` 包装与测试用页构造；页内记录格式 `[u32 body_len][MessagePack Message bytes]`（rmp-serde 直接编码）；`PageBuilder` 持 `Vec<u8>`；`insert_into_active` 在活动页超过 `PAGE_SIZE_BYTES` 时先封页再新建页；超大单条消息独占新页；`decode_from_page` 校验长度边界。
- `segments.rs`：`Segments` 管理每 store 独有实例子目录、固定大小段文件、预算内 `Mmap` LRU 缓存与降级内存 fallback；封段顺序写文件，读取直接映射切片解码，`Drop` 清理实例目录。
- `mod.rs`：`MessageStore` 内部 `Mutex<StoreState>` 管理分块槽位表、活动段、段 live 计数与段元数据；`load` 先取槽位元数据，从活跃段或 mmap 映射切片切出 `[offset..offset+len]`、MessagePack 直接解码为 `Message`（瞬时对象）；`set_slots_live` 维护段 live 计数并在归零时取消映射；`Drop` 释放映射并清理实例目录。
- 依赖：`memmap2` 映射固定大小段文件，无工作线程；消息编码用 rmp-serde（MessagePack）。

- [ ] **Step 4: 运行测试确认通过**

Run 同上，Expected: `message_store` 相关测试全部 PASS；再运行 `cargo check -p codeagent-plugin-session-management --all-targets` PASS。

- [ ] **Step 5: 提交**

```bash
git add Cargo.toml Cargo.lock crates/core/plugins/context-management/session-management/Cargo.toml \
  crates/core/plugins/context-management/session-management/src/codeagent/session/message_store \
  crates/core/plugins/context-management/session-management/src/codeagent/session/mod.rs \
  crates/core/plugins/context-management/session-management/tests/unit/codeagent/session/message_store
git commit -m "[Other] 增加会话消息 swap 分页存储"
```

---

### Task 2: 槽位视图与操作历史（ViewLog）

**Files:**
- Create: `crates/core/plugins/context-management/session-management/src/codeagent/session/view_log.rs`
- Create: `crates/core/plugins/context-management/session-management/tests/unit/codeagent/session/view_log/tests.rs`
- Modify: `crates/core/plugins/context-management/session-management/src/codeagent/session/mod.rs`（声明 `mod view_log;`）

**Interfaces:**
- Consumes: Task 1 的 `MessageStore`、`SlotId`、`SlotMeta`、`SlotKind`、`SlotFlags`、错误类型。
- Produces（均在 `view_log.rs`）：
  - `pub(crate) struct SlotRange { pub first: SlotId, pub count: u32 }`，`fn len(&self) -> usize`、`fn slots(&self) -> impl Iterator<Item = SlotId>`
  - 瞬态写入输入（不落历史、不存进视图）：
    ```rust
    pub(crate) enum Op {
        Append(Vec<Message>),
        Replace { start: usize, end: usize, with: Vec<Message> },
        Insert { at: usize, messages: Vec<Message> },
        Delete { start: usize, end: usize },
        Rewind { keep: usize },
    }
    ```
  - 落历史的槽位操作：
    ```rust
    pub(crate) enum ViewOp {
        Append { slots: SlotRange },
        Replace { start: usize, end: usize, with: SlotRange },
        Insert { at: usize, slots: SlotRange },
        Delete { start: usize, end: usize },
        Rewind { keep: usize },
    }
    ```
  - `pub(crate) struct ViewLog`
    - `pub fn new(swap_dir: PathBuf, ram_budget: usize) -> Self`
    - `pub fn restored(store: Arc<MessageStore>, view_slots: Vec<SlotId>) -> Self`（初始化视图，并按旧 restore 语义为每个视图槽位记录 append 修订；实现可用紧凑字节 `ViewOp` 日志）
    - `pub fn revision(&self) -> u64`
    - `pub fn view_slots(&self) -> &[SlotId]`
    - `pub fn store(&self) -> Arc<MessageStore>`
    - `pub fn apply(&mut self, op: Op) -> Result<u64, MessageStoreError>`（先编码 `with`/messages 得到槽位范围并确保失败不改视图，再修改视图、更新槽位 live 状态、记录 `ViewOp`、revision += 1）
    - `pub fn view_slots_at(&self, revision: u64) -> Option<Vec<SlotId>>`（只重放 `ViewOp` 元数据）
    - `pub fn materialize(&self) -> Result<Vec<Message>, MessageStoreError>`
    - `pub fn materialize_at(&self, revision: u64) -> Result<Option<Vec<Message>>, MessageStoreError>`
    - `pub fn slot(&self, slot: SlotId) -> Option<SlotMeta>`
    - `pub fn position(&self, id: &MessageId) -> Result<Option<usize>, MessageStoreError>`
    - `pub fn last_position(&self, id: &MessageId) -> Result<Option<usize>, MessageStoreError>`
    - `pub fn persisted_bounds(&self, start: usize, end: usize) -> Result<Option<(String, String)>, MessageStoreError>`
    - `pub fn next_persisted(&self, from: usize) -> Result<Option<String>, MessageStoreError>`
    - `pub fn swap_out_dead_pages(&self) -> Result<(), MessageStoreError>`
  - `pub(crate) fn revision_id(u64) -> MessageRevision` / `pub(crate) fn revision_number(&MessageRevision) -> Option<u64>`（保留现有签名）

- [ ] **Step 1: 写失败测试**（`view_log` tests）

至少包含：
- `apply_append_replace_insert_delete_rewind_matches_reference_view`：对同一随机/表驱动操作序列，ViewLog 的 `view_slots` + `materialize` 返回的消息 id/内容与保留的参考模型（test 内按旧 `MessageLog`/`replay` 语义实现）一致，revision 计数一致。
- `view_at_replays_only_slot_metadata_and_materializes_snapshot`：在 append/replace/delete 后，`view_slots_at(r)` 与 `materialize_at(r)` 对应历史快照；目标槽位被移出视图后仍能从 store 加载恢复。
- `position_last_position_persisted_bounds_use_slot_metadata`：重复消息 id、`is_persist=false` 投影副本、`ORIGINAL_UUID` 元数据下的位置/锚点/边界查找与旧行为一致。
- `failed_encode_does_not_mutate_view_or_revision`：用测试注入的编码失败/不可写 store 或超长/hash 计算失败 seam 触发 apply 失败，断言视图和 revision 不变。
- `dead_slots_pages_are_swapped_out`：delete/rewind/replace 移除视图槽位后，仅含 dead 槽位的页状态为冷；再次 `materialize_at` 可加载。
- `duplicate_uuid_and_message_id_collision_verification`：重复 uuid/消息 id 的锚点定位与重复判定走精确校验；测试辅助注入相同 hash 的两个不同 id 时不得误判为同一条。

- [ ] **Step 2: 运行测试确认失败**

Run:
```bash
unset RUSTC_WRAPPER
TMP='D:\Files\CodeAgentCore\tmp\test-temp' TEMP='D:\Files\CodeAgentCore\tmp\test-temp' \
cargo test -p codeagent-plugin-session-management --lib view_log
```
Expected: FAIL（`view_log` 未实现/编译失败）。

- [ ] **Step 3: 实现 ViewLog**

实现要点：
- `ViewLog` 持有 `Arc<MessageStore>`、`view: Vec<SlotId>`、`revision: u64`、紧凑编码的操作历史（记录每个 revision 的 `ViewOp`；append 操作只存槽位范围，不能每消息一个 `String`/`Arc<Message>`/`Message`）。
- `apply`：
  1. 先为 `Op` 中所有新消息 `MessageStore::insert`（`Append`/`Replace::with`/`Insert::messages` 使用 `SlotKind::Transcript` 或 `SlotKind::Inline`：来自普通写入的为 Transcript，来自替换/插入内联的为 Inline），得到连续 `SlotRange`；
  2. 对旧视图：按 `start..=end` 或被 `Rewind`/`Delete` 移除的槽位调用 `set_slot_live(false)`，对新进入视图的槽位调用 `set_slot_live(true)`；
  3. 应用视图 `Vec<SlotId>` 的变化并追加 `ViewOp`、`revision += 1`；任何错误发生在修改视图前，保证失败原子性。
- `position`/`last_position`/`persisted_bounds`/`next_persisted` 只扫描 `SlotMeta` 的 hash/flags，命中候选时加载该槽位消息获取精确 id/uuid/original uuid；不得为查找物化整份视图。
- `ViewOp` 紧凑历史需支持任意 `view_slots_at(revision)`；`materialize_at` 只在输出快照时加载槽位消息。
- 保留旧 `message_log.rs` 直到 Task 3 迁移完成；本任务只新增模块，不改变现有调用方。

- [ ] **Step 4: 运行测试确认通过**

Run:
```bash
unset RUSTC_WRAPPER
TMP='D:\Files\CodeAgentCore\tmp\test-temp' TEMP='D:\Files\CodeAgentCore\tmp\test-temp' \
cargo test -p codeagent-plugin-session-management --lib view_log
```
Expected: PASS；`cargo check -p codeagent-plugin-session-management --all-targets` PASS。

- [ ] **Step 5: 提交**

```bash
git add crates/core/plugins/context-management/session-management/src/codeagent/session/view_log.rs \
  crates/core/plugins/context-management/session-management/src/codeagent/session/mod.rs \
  crates/core/plugins/context-management/session-management/tests/unit/codeagent/session/view_log
git commit -m "[Other] 增加槽位消息视图与操作历史"
```

---

### Task 3: 会话写入/查询迁移到 ViewLog 与分页存储

**Files:**
- Modify: `crates/core/plugins/context-management/session-management/src/codeagent/session/registry.rs`（`SessionEntry.log: ViewLog`）
- Modify: `crates/core/plugins/context-management/session-management/src/codeagent/session/lifecycle.rs`（restore 创建 ViewLog；open/restore 签名传入 swap 目录/预算；dispose 清理）
- Modify: `crates/core/plugins/context-management/session-management/src/codeagent/session/message_api.rs`（适配 `ViewLog` API；去掉 `Arc<Message>` 历史/克隆路径）
- Modify: `crates/core/plugins/context-management/session-management/src/codeagent/session/config.rs`（`pub fn swap_dir(&self, session_id: &SessionId) -> PathBuf = config_home/swap/{session_id}`；`swap_ram_budget` 默认 `DEFAULT_SWAP_RAM_BUDGET_BYTES`）
- Delete after migration: `src/codeagent/session/message_log.rs`、`tests/unit/codeagent/session/message_log/tests.rs`
- Test: 更新/新增 `tests/unit/codeagent/session/message_api/tests.rs`（如已有）及 `tests/unit/codeagent/session/view_log/tests.rs`

**Interfaces:**
- Consumes: Task 1 `MessageStore`、Task 2 `ViewLog` / `Op` / `ViewOp` / `SlotRange` / `revision_id` / `revision_number`。
- Produces:
  - `SessionEntry.log: ViewLog`
  - `Session::messages(&self, session_id, revision) -> Result<MessageView, SessionError>` 内部改为 `log.materialize()` / `log.materialize_at(number)`（返回临时 `Vec<Message>`）。
  - `Session::swap_dir_for(&self, session_id: &SessionId) -> PathBuf`（内部从 `SessionConfig::swap_dir` 取得）
  - `message_api` 的 `plan_*` 使用 `ViewLog` 的 `position`/`last_position`/`persisted_bounds`/`next_persisted`/`messages_in_range`；`Op` 只作为写入计划中的瞬态消息输入，成功提交后 `ViewLog::apply` 编码入分页存储并丢弃消息对象。

- [ ] **Step 1: 写/迁移测试，先让失败可复现**

将原 `message_log/tests.rs` 中对旧 `MessageLog` 的语义覆盖迁入 `view_log/tests.rs`/`message_api` 测试，并新增：
- `append_replace_insert_delete_rewind_via_session_api_preserves_messages`：通过 Session 消息 API 执行各操作后，`get_session_messages` 的结果、修订号和移除事件与旧语义一致；消息对象不再在 `SessionEntry` 可见处的 `log` 中保存 `Message`。
- `message_api_write_failure_rolls_back_view_and_pages`：模拟写入/替换失败（已有失败注入模式），视图/修订/槽位 live 状态保持不变。
- `messages_api_materializes_temporary_view_and_releases`：多次调用 `get_session_messages` 返回独立 Vec，修改返回消息不影响存储；重复调用从分页存储解码得到相同内容。
- `session_restore_builds_paged_view_with_revision_parity`：用现有 restore fixture，断言恢复后 revision、消息列表、`view_at` 行为等价于旧 `MessageLog`。
- `warm_message_paths_do_not_replay_transcript`：在测试用 transcript 服务计数 `read_events`/`read_events_stream` 调用；会话已打开后调用 `get_session_messages`、append/replace/delete、`view_at`，断言不触发新的全量转录读取或重放。

Run:
```bash
unset RUSTC_WRAPPER
TMP='D:\Files\CodeAgentCore\tmp\test-temp' TEMP='D:\Files\CodeAgentCore\tmp\test-temp' \
cargo test -p codeagent-plugin-session-management --lib message_api
```
Expected: FAIL（类型/接口未迁移）。

- [ ] **Step 2: 迁移 session 状态与生命周期恢复**

实现要点：
- `registry::SessionEntry.log` 改为 `ViewLog`；`MessageLog` 构造处替换为 `ViewLog::new(swap_dir, swap_ram_budget)`。
- `lifecycle::restore` 仍可先用现有 `read_history` 返回的记录（Task 4 再改流式），但把每条 `Projected::Message` 通过 `ViewLog::apply(Op::Append(vec![message]))` 或等价恢复接口写入分页存储；确保 restore 后视图槽位与旧实现消息顺序一致；`Restored` 中添加 `summary` 字段（Task 4 填充/完善，先保持可编译）。
- `open` 传入 `config.swap_dir(session_id)` 创建 store；`dispose`/`delete` 清理目录（先实现基础删除，Task 6 补齐迁移/归档/启动清理）。
- 保留 `replay.rs` 作为请求级参考/其他消费者实现（Task 4 再抽取共享 helper）。

- [ ] **Step 3: 迁移 message_api 并移除旧 MessageLog**

实现要点：
- `messages()` 改为 `log.materialize()`/`materialize_at(number)`，错误映射到 `SessionError::Internal` 或现有错误语义。
- `plan_append` / `plan_replace` / `plan_insert` / `plan_delete` / `plan_rewind`：
  - 不再调用 `let view = entry.log.view();` 获取 `&[Message]`；
  - 定位/边界/移除 payload 通过 `ViewLog` 的槽位元数据 API（`messages_in_range` 只加载被移除区间消息并映射错误）；
  - `WritePlan.op` 保留瞬态 `Op`（`Vec<Message>`），提交成功后 `apply` 编码入分页存储；失败路径/部分落盘路径继续按现有 `committed_messages` 逻辑应用到日志。
  - 删除 `Arc<Message>` 包装和相关 import。
- 删除 `message_log.rs` 与 `message_log/tests.rs`，确保没有残留引用（`grep -R "MessageLog"` 为空）。

- [ ] **Step 4: 运行测试确认通过**

Run:
```bash
unset RUSTC_WRAPPER
TMP='D:\Files\CodeAgentCore\tmp\test-temp' TEMP='D:\Files\CodeAgentCore\tmp\test-temp' \
cargo test -p codeagent-plugin-session-management --lib message_api view_log
cargo check -p codeagent-plugin-session-management --all-targets
```
Expected: 上述测试 PASS，check PASS；现有 unit 测试中因类型签名变化需要的测试更新一并完成。

- [ ] **Step 5: 提交**

```bash
git add crates/core/plugins/context-management/session-management/src/codeagent/session \
  crates/core/plugins/context-management/session-management/tests/unit/codeagent/session
git commit -m "[Other] 会话消息读写迁移到分页槽位视图"
```

---

### Task 4: 冷启动流式重放与摘要缓存

**Files:**
- Modify: `crates/core/plugins/context-management/session-management/src/codeagent/session/lifecycle.rs`
- Modify: `crates/core/plugins/context-management/session-management/src/codeagent/session/queries.rs`
- Modify: `crates/core/plugins/context-management/session-management/src/codeagent/session/session.rs`（`SessionInner`/`SessionEntry` 摘要字段与访问）
- Modify: `crates/core/plugins/context-management/session-management/src/codeagent/session/replay.rs`（把 op 解析/legacy boundary/apply 所需 helper 提升为 `pub(crate)` 供流式重放复用，保留现有公开 `replay*` 行为）
- Modify: `crates/core/plugins/context-management/session-management/src/codeagent/transcript_jsonl/lite.rs`（新增只读 head 窗口/文件元信息的 crate 内 helper，例如 `pub(crate) fn head_prompt_for_path(path: &Path) -> Option<String>`；不得改变现有 `scan_summaries` 语义）
- Test: `crates/core/plugins/context-management/session-management/tests/unit/codeagent/session/lifecycle/tests.rs`（如已有则更新/新增）

**Interfaces:**
- Consumes: Task 2/3 `ViewLog`、`Op`/`ViewOp`；transcript 的 `TranscriptService.api.read_events_stream(TranscriptTarget, ReadStreamParams, ReadChunk::Batch(256))`（已合入契约，返回 `BoxEntryStream`）；`TranscriptApi::get_transcript_path`。
- Produces:
  - `Session::open` 不再调用返回完整 `Vec<EntryRecord>` 的 `read_history`；改为流式重放函数：
    - `async fn restore_streaming(&self, session_id: &SessionId, swap_dir: PathBuf, swap_ram_budget: usize) -> Result<Restored, SessionError>`
    - 内部按 batch 消费条目，构建 `ViewLog`/`MessageStore`、`Restored` 摘要与 init/cwd 事实；branch 转录流式读取返回 `BackendError` 时按 fallback 使用 `read_events` + 现有 `replay_owned`（保证旧行为，日志 debug 说明）。
  - `SessionTranscriptSummary`（放 `session.rs` 或 `queries.rs`，字段 `file_size: u64`, `message_count: u64`, `created_at: u64`, `updated_at: u64`, `first_prompt: Option<String>`），存入 `SessionEntry`/`Restored`；`queries::get_session` 对已登记会话直接使用该摘要（不调用 `list_transcripts`）；未登记会话保持现有路径。
  - `SessionConfig`/`restore_streaming` 中缺省页大小/预算来自 Task 1 常量。

- [ ] **Step 1: 写失败测试**

在 `lifecycle/tests`（或现有 session restore 测试位置）新增：
- `streaming_restore_matches_existing_replay_fixture`：用含 init、metadata、user/assistant、replace/insert/delete/rewind/compact、旧 `system` 边界条目的 fixture，比较新流式恢复的视图消息、cwd/init 信息、created 时间与旧 restore/replay 结果一致。
- `streaming_restore_handles_legacy_branch_and_edge_lines`：旧格式无行内修订号、分支指针转录（走 fallback）、损坏/空行/无换行尾行/超大行不 panic 且语义正确。
- `streaming_restore_releases_each_batch`：用测试用 `TranscriptApi` 假实现/计数流断言 `read_events_stream` 被消费完整、流程不调用全量 `read_events`（分支 fallback 除外），并能在流中途出错时返回既有错误而非部分成功。
- `get_session_for_registered_session_uses_cached_summary_and_skips_transcript_scan`：注册会话后调用 `get_session`，断言摘要字段正确且 `list_transcripts`/全量摘要扫描调用次数为 0；未登记会话仍保持原行为。
- `summary_fields_match_lite_scan_fixture`：对照 `lite::scan_file` 的 `message_count/file_size/created_at/updated_at/first_prompt`（fixture 内包含首条 `first-prompt` 与普通 user prompt 两种场景），恢复摘要一致。

Run:
```bash
unset RUSTC_WRAPPER
TMP='D:\Files\CodeAgentCore\tmp\test-temp' TEMP='D:\Files\CodeAgentCore\tmp\test-temp' \
cargo test -p codeagent-plugin-session-management --lib lifecycle
```
Expected: FAIL（新接口/行为未实现）。

- [ ] **Step 2: 实现流式恢复与摘要缓存**

实现要点：
- `read_events_stream` 参数：`ReadStreamParams { select: None, key_values: None, range: Default::default(), limit: None, direction: ReadDirection::Forward, skip_file_history_snapshots: false }`，`ReadChunk::Batch(256)`；逐 batch 处理 `Result<Vec<EntryRecord>, TranscriptError>`，每批结束释放 `Vec`/`Value`。
- 记录处理：
  - 先提取 init/元数据/cwd/摘要计数（`transcript message` 与 op inline 计数按 `lite::message_count` 语义；首/末 timestamp 来自记录 `created_at` 或 entry timestamp，与 lite 精确口径一致）；
  - 消息/操作应用复用 `replay.rs` 的 op 解析/legacy 边界 helper，在槽位视图上增量应用，不保存 `Vec<EntryRecord>`；`op.with` 内联消息投影为 `Message` 后插入分页 store 槽位；
  - 对默认 `ReplayOptions` 之外的请求级 replay（display/search/export/fork/recap）保持原实现，不改变其行为；只抽取可复用 helper。
- 解析完成后创建 `ViewLog::restored(store, final_live_view_slots)`（保留旧修订号语义：恢复后视图每条 live 消息对应一次 append 修订；需在测试中锁定）。
- 摘要：
  - 通过 `transcript.api.get_transcript_path(&TranscriptTarget::Session(session_id))` 获取路径后读 `fs::metadata` 得 `file_size`；用 `lite::head_prompt_for_path`（最多 64KiB head 窗口）取 `first_prompt`；`message_count/created_at/updated_at` 用流式重放期间统计值；后端不支持路径/取不到时回退现有 `transcript_summary`（并接受 fallback 的完整扫描仅限非注册/不支持场景）。
  - `queries.rs` 中 `get_session`：若会话已登记且有缓存摘要，直接用缓存；`transcript_summary` 仅在未登记/缓存缺失时调用。确保 hook 的 `state_restored` 过程中 `get_session` 不再触发 `list_transcripts`。
- 删除 `read_history` 中不再使用的全量路径（若其他调用方存在则保留并标注内部使用，但 `open` 不再走它）。

- [ ] **Step 3: 运行测试确认通过**

Run:
```bash
unset RUSTC_WRAPPER
TMP='D:\Files\CodeAgentCore\tmp\test-temp' TEMP='D:\Files\CodeAgentCore\tmp\test-temp' \
cargo test -p codeagent-plugin-session-management --lib lifecycle
cargo test -p codeagent-plugin-session-management --lib queries
```
Expected: 相关测试 PASS；现有 restore/lifecycle/legacy/branch 测试通过。

- [ ] **Step 4: 提交**

```bash
git add crates/core/plugins/context-management/session-management/src/codeagent/session \
  crates/core/plugins/context-management/session-management/src/codeagent/transcript_jsonl/lite.rs \
  crates/core/plugins/context-management/session-management/tests
git commit -m "[Other] 冷启动流式重放并缓存会话摘要"
```

---

### Task 5: `/message` 槽位流式输出

**Files:**
- Modify: `crates/core/plugins/context-management/session-management/src/codeagent/session/queries.rs` / `session.rs`（新增 concrete `Session` 快照方法）
- Modify: `crates/core/plugins/context-management/session-management/src/plugin/codeagent/session.rs`（`session_http::register` 传入 concrete `Session`）
- Modify: `crates/core/plugins/context-management/session-management/src/plugin/codeagent/session_http.rs`（message handler 改为流式 Response）
- Modify: `crates/core/plugins/context-management/session-management/src/plugin/codeagent/session_http/messages.rs`（改为 chunk writer + 槽位流式渲染；保留必要的 pre-compact fallback）
- Test: `tests/unit/codeagent/session/message_view/tests.rs`（新）与 `tests/plugin/http.rs`（新增/扩充）

**Interfaces:**
- Consumes: Task 3 `ViewLog::store()/view_slots()`、Task 1 `MessageStore::load/slot_meta`、Task 2 `SlotMeta` flags。
- Produces:
  - `pub(crate) struct MessageStreamSnapshot { pub session_id: SessionId, pub slots: Arc<[SlotId]>, pub store: Arc<MessageStore> }`（`Clone`）
  - `Session::message_stream_snapshot(&self, session_id: &SessionId, parent_session_id: Option<&SessionId>) -> Result<MessageStreamSnapshot, SessionError>`：未登记时先 `open`，登记后在读锁内拷贝槽位快照与 store Arc，不拷贝消息正文。
  - `session_http/messages.rs`:
    - `pub(super) fn render_stream(session_id: &str, snapshot: MessageStreamSnapshot) -> impl Stream<Item = Result<Bytes, io::Error>> + Send + 'static`（内部 `spawn_blocking` 生产者 + 有界 mpsc channel，例如容量 4；chunk 大小 64KiB）
    - `ChunkWriter`：把现有 `render_response` 的字节写出函数改为向有界 chunk writer 写入，达到 chunk 阈值即 flush；保留 `render_response` 仅用于必要的 pre-compact/fallback 路径或作为测试 oracle。
    - `messages()` handler 返回 `Response`，默认路径直接返回 `Body::from_stream(render_stream(...))`；`showPreCompactMessages` 打开时沿用现有展示视角 fallback（临时物化并流式写出）。
  - 流式渲染语义：
    - 同 `info.id` 合并：按 `SlotMeta.message_id_hash` 建立临时分组表（仅元数据），hash 命中时加载候选消息校验真实 id，碰撞不误合并；每组按现有规则 `info` 取最后条目、`created` 取最早条目、parts 拼接并重编号。
    - `parentID` 用单次顺序游标维护 `last_user_side`；mute 跳过；system/boundary 跳过；attachment/extension 校验与 compact summary 前缀剥离、文本/推理/工具 state 保持现有输出。
    - 工具结果：先扫描视图槽位 `flags.has_tool_result()` 的槽位，只加载这些结果消息建立 `tool_call_id -> (Message, MessageBlock)` 临时映射；不为所有消息构造副本。
    - 逐组加载该组消息（临时 `Vec<Message>` 仅限当前组）写出后立即释放；不构造全量 `Vec<Message>`/`Vec<u8>`。

- [ ] **Step 1: 写失败测试**

新增 `message_view` 单元测试与 `http` 插件测试：
- `streamed_message_response_equals_buffered_renderer_for_all_message_kinds`：构造含 user/assistant thinking/text/tool_use/tool_result/attachment/extension/compact summary/mute/system/boundary/同 id 多条目（含非相邻同 id 场景）的快照，汇总流式 chunks 为 JSON 后与参考 `render_response` 解析结果逐字段相等；改变 chunk 大小（例如 7 字节、64KiB）输出仍相等。
- `streaming_only_loads_tool_result_slots`：用测试 store 计数/记录加载槽位，断言普通消息渲染不把所有槽位一次性加载；工具结果仅加载带 `has_tool_result` 标记的槽位及当前组。
- `message_stream_snapshot_does_not_share_mutable_view`：流式过程中并发追加/操作消息，已开始的流输出对应快照槽位且无死锁；新请求可见新视图。
- `http_message_endpoint_streams_large_response_with_bounded_chunks`：插件 HTTP 测试构造较大视图，断言响应 JSON 正确且 handler 不调用全量 `get_session_messages` 物化路径（用测试计数/构造验证默认路径）。
- `pre_compact_display_fallback_still_works`：`showPreCompactMessages` 开启时现有展示视角行为不回归。

Run:
```bash
unset RUSTC_WRAPPER
TMP='D:\Files\CodeAgentCore\tmp\test-temp' TEMP='D:\Files\CodeAgentCore\tmp\test-temp' \
cargo test -p codeagent-plugin-session-management --lib message_view
```
Expected: FAIL（新接口未实现）。

- [ ] **Step 2: 实现快照、chunk writer 与流式 handler**

实现要点：
- `Session::message_stream_snapshot` 使用现有 `open`/`registered` 逻辑（避免二次全量 replay）；返回槽位快照与 store Arc；持锁时间只覆盖槽位拷贝。
- `render_stream` 生产者运行在 `spawn_blocking`（或专用阻塞任务），在阻塞线程加载页/解码消息；通过有界 `tokio::sync::mpsc` 发送 `Bytes` chunks 给 axum body stream；生产者错误以 `io::Error` 结束流并记录 warn。
- 从现有 `messages.rs` 提取/复用字段写出逻辑，修改签名接收 `ChunkWriter`；`write_json_str`、`write_u64`、`write_f64`、`part_json` 等保持等价；`part_json` 的工具结果索引改由当前请求的临时工具结果 map 提供。
- 默认 handler 不再调用 `sessions.api.get_session_messages`；使用 concrete `Session` 参数（`session_http::register` 增加参数并更新 `plugin/codeagent/session.rs` 唯一调用方）。`messages()` still needs `sessions`/`transcripts`/`settings` for pre-compact fallback/check errors; keep signatures clean.
- 确保 streaming 写入按消息/组临时释放；不新增常驻缓存。

- [ ] **Step 3: 运行测试确认通过**

Run:
```bash
unset RUSTC_WRAPPER
TMP='D:\Files\CodeAgentCore\tmp\test-temp' TEMP='D:\Files\CodeAgentCore\tmp\test-temp' \
cargo test -p codeagent-plugin-session-management --lib message_view
cargo test -p codeagent-plugin-session-management --test plugin http
```
Expected: 新测试 PASS，现有 HTTP/plugin 测试（除已知 malformed-id 既有失败）PASS。

- [ ] **Step 4: 提交**

```bash
git add crates/core/plugins/context-management/session-management/src/codeagent/session \
  crates/core/plugins/context-management/session-management/src/plugin/codeagent/session.rs \
  crates/core/plugins/context-management/session-management/src/plugin/codeagent/session_http.rs \
  crates/core/plugins/context-management/session-management/src/plugin/codeagent/session_http \
  crates/core/plugins/context-management/session-management/tests
git commit -m "[Other] /message 改为槽位快照流式输出"
```

---

### Task 6: swap 生命周期、清理与并发/降级验证

**Files:**
- Modify: `crates/core/plugins/context-management/session-management/src/codeagent/session/lifecycle.rs`（dispose/delete/archive/relocate/fork 清理/创建 swap 目录）
- Modify: `crates/core/plugins/context-management/session-management/src/codeagent/session/config.rs`（`swap_dir`、`swap_root`、启动清理 helper）
- Modify: `crates/core/plugins/context-management/session-management/src/plugin/codeagent/session.rs`（插件 apply/清理调用）
- Test: `tests/unit/codeagent/session/lifecycle/tests.rs`、`tests/integration` / `tests/plugin` 新增生命周期/并发测试

**Interfaces:**
- Consumes: Task 3/4/5 的 `SessionConfig`、`MessageStore`、`Session`。
- Produces:
  - `SessionConfig::swap_dir(&self, session_id: &SessionId) -> PathBuf`
  - `SessionConfig::swap_root(&self) -> PathBuf`
  - `pub(crate) fn cleanup_swap_root(config_home: &Path)`（插件启动时清理孤立/上次进程遗留 swap 根目录；实现遵循单进程单一配置根假设并在日志说明）
  - `Session::remove_swap_dir(&self, session_id)`（delete/archive/relocate/fork 失败回滚/关闭时调用；fork 子会话按需新建）
  - 生命周期/并发测试接口：swap 目录存在/文件数量/清理断言、模拟 swap IO 失败的注入 seam（复用 Task 1 测试辅助或 `Segments` 的 `#[cfg(test)]` seam）。

- [ ] **Step 1: 写失败/回归测试**

- `delete_archive_relocate_fork_clean_or_create_swap_dirs`：删除/归档会话后对应 swap 目录不存在；fork 子会话打开后有自己的 swap 目录且不与父会话共用；relocate 失败不误删源 swap；关闭会话释放目录。
- `plugin_startup_cleans_orphan_swap_root_entries`：构造孤立 swap 目录/文件，启动清理 helper 后已清空。
- `concurrent_stream_and_writes_are_consistent`：同一会话在 `/message` 流式输出期间并发 append/replace；断言无死锁、响应仍为合法 JSON/与快照语义一致、swap 页访问正常。
- `swap_io_failure_degrades_without_losing_view`：用注入失败让页换出/写盘失败，读取/后续操作仍正确，告警可观察，不丢消息。

Run:
```bash
unset RUSTC_WRAPPER
TMP='D:\Files\CodeAgentCore\tmp\test-temp' TEMP='D:\Files\CodeAgentCore\tmp\test-temp' \
cargo test -p codeagent-plugin-session-management --lib lifecycle
```
Expected: 新测试 FAIL（清理/接口未实现）。

- [ ] **Step 2: 实现生命周期与清理**

- `SessionConfig` 增加 swap 路径方法与默认预算；`plugin/codeagent/session.rs` apply 开始清理 swap root（或按会话惰性清理，确保不在其他进程会话误删；按 spec 单进程配置根假设）。
- session dispose/delete/archive/relocate/fork 现有清理点插入 swap 目录移除；失败路径按现有事务顺序处理；`drop`/关闭的 pool 句柄由 ViewLog drop 释放。
- 并发锁顺序检查：消息写锁 → store 内部锁；流式快照在锁外加载 store；store 内部锁顺序避免双锁死。

- [ ] **Step 3: 运行全部受影响测试**

Run:
```bash
unset RUSTC_WRAPPER
TMP='D:\Files\CodeAgentCore\tmp\test-temp' TEMP='D:\Files\CodeAgentCore\tmp\test-temp' \
cargo test -p codeagent-plugin-session-management --lib
cargo test -p codeagent-plugin-session-management --test plugin
```
Expected: 除仓库已知 3 个 malformed session id 既有失败外全部 PASS（记录结果）。

- [ ] **Step 4: 提交**

```bash
git add crates/core/plugins/context-management/session-management/src/codeagent/session \
  crates/core/plugins/context-management/session-management/src/plugin/codeagent/session.rs \
  crates/core/plugins/context-management/session-management/tests
git commit -m "[Other] 管理会话 swap 目录生命周期与并发降级"
```

---

### Task 7: 全量验证、压测、黑盒与更新 PR

**Files:**
- Modify/Update（临时、忽略目录）: `tmp/scale/probe.py`（增加 swap 文件数量/峰值 RSS/冷热指标输出；如需按会话目录统计 swap 文件）
- 复用/更新: `tmp/blackbox/blackbox.py`
- 不改生产文件（除非验证发现缺陷，回到对应任务修复并补测试）

**Interfaces:**
- Consumes: 全部实现。
- Produces: 完整验证结果、单 commit、更新 PR !736。

- [ ] **Step 1: 静态检查与既有测试**

Run:
```bash
unset RUSTC_WRAPPER
TMP='D:\Files\CodeAgentCore\tmp\test-temp' TEMP='D:\Files\CodeAgentCore\tmp\test-temp' \
cargo fmt -p codeagent-plugin-session-management
cargo clippy -p codeagent-plugin-session-management --all-targets
cargo doc -p codeagent-plugin-session-management --no-deps
cargo test -p codeagent-plugin-session-management --lib
cargo test -p codeagent-plugin-session-management --test plugin
cargo test -p codeagent-plugin-session-management --test integration
```
Expected: fmt/clippy/doc 无新增警告；lib 全通过；plugin/integration 仅既有已知失败（3 malformed session id、`worktree_hooks_override_git_create_and_remove`），并在结果中记录。

- [ ] **Step 2: 黑盒验证**

启动本地 mock（端口 8790，reasoning 为空、content 为“黑盒验证回答：收到。”），运行：
```bash
cd /d/Files/CodeAgentCore
CODEAGENT_BIN='D:\Files\CodeAgentCore\.agents\worktrees\transcript-stream\target\debug\codeagent.exe' \
python -B tmp/blackbox/blackbox.py
```
Expected: 19 checks / 0 failures（大转录、replace 重放、压缩视图、导出、fork、重启一致性）。

- [ ] **Step 3: 100MiB / 1GiB 压测（dev 与 release）**

按 spec 口径运行 `tmp/scale/probe.py`（先构建 dev，再在磁盘允许时构建 release；结果记录 TTFB/总时长/峰值 RSS/swap 文件数）：
- 验证 100MiB：常驻/热路径峰值 RSS ≤150MiB；
- 验证 1GiB：常驻/热路径峰值 RSS ≤300MiB（不含模型请求临时物化）；
- 验证 1GiB release 冷启动 ≤5s、热 `/message` TTFB ≤200ms 且流式内存有界；
- 若未达指标，调整默认参数/实现后重跑，并在最终答复说明实测值；不得用临时脚本改动替代生产实现。
- 同时验证同进程内只有冷启动发生 1 次全量重放（测试钩子/日志断言），热请求不重放。

- [ ] **Step 4: 整理单提交并更新 PR !736**

```bash
git status --short
# 确保所有实现/设计/计划文档与测试已跟踪，无临时产物
git log --oneline c0002ecce..HEAD
# 整理为单个提交（包含本次实现、设计与计划文档），再 force-push 到 perf/session-read-path
git reset --soft c0002ecce
git add -A
# 按 .gitmessage 模板与 commit-msg 钩子生成提交信息
git commit
GIT_TERMINAL_PROMPT=0 git push --force-with-lease origin perf/session-read-path
```
确认 PR !736 的 head SHA 更新为单提交、mergeable True；将本计划与验证结果补充到 PR 描述（保持模板字段）。

- [ ] **Step 5: 清理与收尾**

- 删除 `tmp/scale/*mib` 大数据目录、mock 进程/临时配置；保留忽略目录中的压测脚本/结果与黑盒证据供验收。
- 检查没有把设计文档/计划文档之外的临时文件、swap 目录、日志提交进 git。
- 最终答复报告：PR 链接、commit SHA、实现的架构变更、实测指标对比（优化前/后）、测试/黑盒结果、已知既有失败与清理审查结果。
