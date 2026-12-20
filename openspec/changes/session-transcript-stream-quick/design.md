## Context

`read_events` 是转录唯一的读取入口：定位文件 → 整份加载 → 重放（`op`、压缩边界、branch 基线）→ 过滤 → 按 `direction` 截取 → 返回视图列表。转录层因此承担了视图处理，并且必须整份读入，条目量大的会话把整个文件驻留内存。

按职责拆开后：转录只负责事件的读取与记录，`op` 重放归会话层；读取本身改为按有界读缓冲逐段扫描，`read_events` 也复用这条路径（`Full` 全读）。

## Goals / Non-Goals

**Goals:**

- 转录层 `read_events` / `read_events_stream` 只返回**原始条目**（落盘顺序），不做视图重放。
- 视图重放（`insert` / `delete` / `replace` / `rewind` / `compact`）移到会话层 `session::replay`；删除 `post_compact_only`，默认重放全部记录。
- 流式读取按固定大小读缓冲逐段读取：正向逐行、反向块回扫，同一时刻只驻留一个读块、一条待解析行与一个待交付批次。
- entry 粒度分批：`Single` / `Batch(n)` / `Bytes(n)` / `Full`；`bytes = 0` 等价于不设字节上限。
- 失败可区分：读取失败以一个 `Err` 项结束；待落盘会话为空流；路由失败为一个 `Err` 项；branch 转录拒绝流式读取。
- 契约仓只声明形状与语义，零实现；`ReadOptions` 收敛为逐条开关。
- 消息视图语义（展示 / 搜索 / 恢复 / 分支 / 导出）与变更前一致。

**Non-Goals:**

- 不做实时 tail：流只覆盖当前已落盘的历史。
- 不把 `op` 重放留在转录层；不在本次调整条目类型的定义位置（仍暂时放在转录契约里）。
- 不实现 branch 转录的流式读取（基线需要拼接父会话记录，调用方用 `read_events`）。

## Decisions

### 1. 职责拆分：转录只读原始事件，视图重放归会话

- 转录：`read_events` 返回落盘顺序的原始条目，包括 `op`、压缩/回退边界、被删除的旧消息；branch 形态先把父会话基线拼在本会话记录之前（记录拼接，不是视图重放）。
- 会话：`session::replay` 按文件顺序重放 `op` 得到消息视图；展示、搜索、恢复、分支、导出、摘要等读取点在拿到原始条目后按各自语义调用它。
- 为什么这样拆：`delete` / `replace` / `rewind` 会修改已经产出的内容，视图不能在转录层以流式方式产出；把重放放到会话层后，转录层只剩逐条可判定的读取。

### 2. 契约：只声明，`ReadOptions` 收敛

```rust
pub struct ReadOptions {
    pub confirmed: Option<ConfirmedRead>,
    pub skip_file_history_snapshots: bool,
}

pub enum ReadChunk { Single, Batch(u32), Bytes(u32), Full }

pub struct ReadStreamParams {
    pub select: Option<Vec<EntryType>>,
    pub key_values: Option<KvFilter>,
    pub range: ReadRange,
    pub limit: Option<u32>,
    pub direction: ReadDirection,
    pub skip_file_history_snapshots: bool,
}

pub type BoxEntryStream<'a> =
    Pin<Box<dyn Stream<Item = Result<Vec<EntryRecord>, TranscriptError>> + Send + 'a>>;
```

- 删除的链视图开关（`keep_dead_branches` / `keep_all_leaves` / `post_compact_only` / `keep_pre_compact`）移到会话层的 `ReplayOptions`；`skip_pre_boundary_metadata` 是空操作，一并删除。
- `post_compact_only` 不保留：压实的替换区间不一定是全部历史消息，按「最后一个压缩边界之后」截断会丢掉边界之后的消息。
- `ReadChunk::Bytes(0)` 表示不设字节上限（全读），`Full` 表示不分块一次读完。
- 两个 trait 的 `read_events_stream` 都是必需方法：契约不承载分块实现；后端方法以 `Arc<Self>` 接收句柄并由流持有，`TranscriptStoreBackend` 因此加 `'static`。

### 3. `read_events` 复用流式读取

`read_events` 不再单独维护整份加载路径：

1. `read_all_events(target, stream_params)`：先 `probe_head` 探测文件头（格式版本与分支基线是文件级信息，不能被流过滤掉）；用 `read_events_stream`（`ReadChunk::Full`）读完自身文件；branch 形态再按既有规则拼接父会话基线（剔除分支指针与父会话 init）；
2. 对收集到的原始条目应用 `key_values` / `range` / `limit` 与方向截取，返回。

`select` 与 `skip_file_history_snapshots` 下推到流式读取的 `ReadStreamParams`，让未选中的现代行在解析前就被剔除；`key_values` / 区间 / `limit` / 方向仍收齐后处理（与不推下时行为一致）。`Full` 只影响交付批次，文件读取仍按 1 MiB 读缓冲逐段进行。

### 4. JSONL 流式扫描（正向 / 反向）

- 正向：`BufReader::with_capacity(1 MiB)` + `read_until` 逐行解析；首条可解析记录校验 `format`；首条是 `branch` 时后续无行内修订号的行按记录数减一编号；末尾半行丢弃。单行可以大于读缓冲（`read_until` 跨缓冲累积），不会被截断。
- 反向：先读首条可解析记录做格式校验与旧格式探测；旧格式（无行内修订号）先正向统计条数再反向编号；从文件尾部按 1 MiB 块回扫、块内从右往左切行，跨块左边界半行用 carry 拼接；`carry` 是否已被后续块里的换行终止单独标记（文件开头超过一块的首行因此是完整行而不是半行）；末尾无换行的半行丢弃（含超过一块的半行）。
- branch 转录（首行是基线指针）在公共流式入口返回 `BackendError`；`read_all_events` 内部允许它（之后自行拼基线）。
- 解析前剔除：`select` 或 `skip_file_history_snapshots` 生效时，用 `format::scan_line_tags` 只扫行内顶层 `type` / `subtype` 判定类别（不构建 `Value`）；未选中的现代行直接丢弃，不做 JSON 解析。带顶层 `_codeagentRevision` 的行才走捷径：旧格式按已解析条数编号、分支指针没有行内修订号，二者仍完整解析；键值含转义、重复键或结构异常时也回退完整解析。正向的首条可解析记录先完整解析（格式版本与分支指针判定），之后才允许早退。

### 5. 分块与背压

- `StreamPlan` 统一过滤、区间、`limit` 与分块；满批条件为条目数达到 `max_entries` 或累计行字节达到 `max_bytes`，`Full` / `Bytes(0)` 都不封顶，只在扫描结束时交出末批。
- `limit` 在每轮循环入口检查：恰好在批次边界达到上限时不会多读文件。
- 生产者跑在 `spawn_blocking` 上，通过容量 2 的有界通道交付；消费方丢弃流后 `blocking_send` 失败即退出。

### 6. 会话层重放

`session/replay.rs`（从 `transcript_jsonl/replay.rs` 移入）：

- `ReplayOptions { keep_dead_branches, keep_pre_compact }`；
- `replay(records, options)`：`keep_dead_branches` 走历史视图（内容条目 + op 内联条目），否则按文件顺序重放 `op`（`compact` 在 `keep_pre_compact` 时不替换区间）；
- `replay_view` 供读取点直接使用，诊断按 debug 记录。

各读取点：

| 读取点 | 重放方式 |
|---|---|
| `session/display`（展示 / 压缩前消息） | `keep_pre_compact: true` |
| `session/queries`（会话详情、跨项目恢复） | 取 init 时按 `SessionInit` 过滤，不重放 |
| `session/search`（检索摘录） | `keep_pre_compact: true` |
| `session/lifecycle`（恢复模型视图） | 默认重放（压缩替换生效） |
| `session/fork`（读源会话） | 默认重放；父会话 ID 按 `SessionInit` 过滤 |
| `session_export`（完整历史） | `keep_dead_branches: true, keep_pre_compact: true` |
| `context_recap`（磁盘回退） | 默认重放 |
| `session_meta/read`（元数据） | 原始条目（元数据不受 op 影响） |

### 7. 服务层与内存实现

- `Transcript::read_events_stream`：待落盘会话空流；按会话路由并把 `Arc<dyn TranscriptStoreBackend>` 交给后端；路由失败一个 `Err` 项。
- 内存后端与测试替身：`read_events` 返回原始条目（按 range / select / skip 过滤），`read_events_stream` 用 Core 的 `chunked_entries_stream` 或空流补必需方法。
- `read_events` 与流式读取共用 `resolve_read_target`（定位、非法 ID、删除栅栏、子代理文件缺失的语义一致）。

### 8. 交付顺序（跨仓）

契约仓分支基于本仓已锁定的契约提交（`cc84067`），只加声明；合入 master 时是加法合并（已在本地 `git merge` 验证无冲突）。

契约 PR（CodeAgentContracts!168）先合入，本仓随后 rebase 到 master 并刷新 `Cargo.lock` 到契约 master：在契约合入前，Core 的锁文件无法指向包含本变更的契约提交；本地验证可用临时 `[patch]` 指向契约分支，**不提交**该 patch。

## 文件结构

| 仓库 | 文件 | 改动 | 任务 |
|---|---|---|---|
| 契约仓 | `.../transcript/transcript/stream.rs` | 只声明 `ReadChunk`、`ReadStreamParams`、`BoxEntryStream` | 1.1 |
| 契约仓 | `.../transcript/transcript/types.rs` | `ReadOptions` 收敛为 `confirmed` + `skip_file_history_snapshots` | 1.2 |
| 契约仓 | `.../transcript/transcript/api.rs` | 两个 trait 声明必需方法；`read_events` 文档改为原始条目 | 1.3 |
| 契约仓 | `.../tests/transcript_path.rs` | 测试替身补必需方法 | 1.4 |
| 本仓 | `crates/core/contracts/context-management-contracts/src/transcript/stream.rs` | `ReadChunkExt`、`chunked_entries_stream`、空流 / 错误流 | 2.1 |
| 本仓 | `.../src/codeagent/transcript_jsonl/stream.rs` | 正向逐行读、反向块回扫、计划 / 分块 / 背压生产者；超长行跨块拼接与解析前剔除 | 2.2 |
| 本仓 | `.../src/codeagent/transcript_jsonl/format.rs` | `scan_line_tags`：只扫顶层 `type` / `subtype` / `_codeagentRevision`（不构建 `Value`） | 2.2 |
| 本仓 | `.../src/codeagent/transcript_jsonl/store.rs` | `read_all_events`（流式 `Full` + 基线拼接）、原始 `read_events`、流式入口 | 2.3 |
| 本仓 | `.../src/codeagent/session/replay.rs` | 从 `transcript_jsonl/replay.rs` 移入；删 `post_compact_only` | 2.4 |
| 本仓 | `.../src/codeagent/session/{display,queries,search,lifecycle,fork}.rs`、`session_export/export.rs`、`context_recap/context_recap.rs` | 拿到原始条目后按各自语义重放 | 2.5 |
| 本仓 | `.../src/codeagent/transcript_jsonl/{format,store/fork}.rs` | `last_compact_index` / `fork_tail_from_compact` 留在转录侧（记录复制） | 2.6 |
| 本仓 | 测试替身与集成测试 | 原始读取断言、重放用例搬到 session | 3.1 |

## Test Design

| 行为 | 用例 | 断言 |
|---|---|---|
| 正向顺序 | `forward_reads_entries_in_file_order` | 按落盘顺序逐条 |
| 批量 / 字节 / 全读 | `forward_batches_entries_by_*` / `forward_full_chunk_*` | 条数、字节、`Full` 与 `Bytes(0)` |
| 过滤 / 区间 / limit | `forward_applies_range_limit_and_select` | 先过滤再截断，limit 立即停止 |
| 格式校验 | `forward_rejects_an_unsupported_format` | 首条记录格式不符 → 一个 `Err` |
| 损坏行 / 半行 | `forward_skips_corrupt_lines_and_a_partial_tail` | 跳过损坏行与末尾半行 |
| 不整份读入 | `forward_does_not_read_the_whole_file_for_the_first_batch` | 取首批时读入字节 < 文件一半 |
| 反向 / 旧格式 / 分支指针 | `backward_*` | 逆序、预扫描编号、指针修订号 0 |
| branch 拒绝 | 流式入口 | 首行是基线指针 → `BackendError` |
| 会话重放 | `session/replay/tests.rs`（从 JSONL replay 用例迁入） | `op` 语义、历史视图、`keep_pre_compact` |
| 原始读取 | JSONL 集成测试 | `read_events` 返回原始顺序（含 op / 边界 / 旧消息） |
| 超长行 | `forward_reads_a_line_larger_than_the_read_buffer` / `backward_reads_a_line_larger_than_the_read_buffer` / `both_directions_read_large_first_and_last_lines` / `partial_tail_larger_than_a_block_is_dropped_in_both_directions` | 单行 > 1 MiB 正反向完整读出、首尾超长行、超长半行丢弃 |
| 解析前剔除 | `scan_line_tags_*` / `select_prefilter_decides_without_parsing_json` / `select_and_snapshot_filters_work_in_both_directions` | 顶层 type/subtype 与 `entry_type` 一致；转义/重复键/旧格式/分支指针回退解析；现代行按 select / 跳过快照剔行且正反向正确；旧格式编号不变 |
| `read_events` 下推 | `read_events_selects_with_a_line_larger_than_the_read_buffer` | 集成测试：select + 1.1 MiB 行 + 反向 limit |
| 视图回归 | 展示 / 搜索 / 恢复 / 分支 / 导出 / 摘要既有用例 | 消息视图与变更前一致 |

## Risks / Trade-offs

- 契约 `ReadOptions` 收缩是对实现方的破坏性变更：使用链视图开关的调用方必须改用会话层重放。
- `post_compact_only` 删除后，没有「只读压缩边界之后」的快捷读取；调用方按完整历史 + 会话视图处理。
- 流式读取不返回视图，调用方需要重放时必须自己组合（会话层已封装）。
- 反向读取会先读一次首行做格式校验；旧格式再多一遍计数扫描（现代写入端都有行内修订号，常规数据单遍）。
- `TranscriptStoreBackend: 'static` 与后端的 `Arc<Self>` 接收方式是声明层面的收紧。
