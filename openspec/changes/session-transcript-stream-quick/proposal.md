## Why

转录层只负责事件的读取与记录，不承担处理逻辑：`op`（插入 / 删除 / 替换 / 回退 / 压缩）对消息视图的影响属于会话层的视图重放。当前 `read_events` 在 JSONL 后端里顺带做重放，并且必须整份读入后才返回，条目量大的会话因此把整个文件驻留内存。

本次把职责拆开：

1. `read_events` 只读**原始事件**（落盘顺序），底层复用流式接口全读；
2. `op` 重放移到会话层（`session::replay`），删除 `post_compact_only`——压实的替换区间不一定是全部历史消息，按「最后一个压缩边界之后」截断会丢掉边界之后的消息，不再保留这条捷径；
3. 新增按有界缓冲逐段读取的流式接口，供大转录按批消费。

## What Changes

- 契约仓 `context-management-contracts`：
  - `ReadOptions` 删除链视图开关（`keep_dead_branches` / `keep_all_leaves` / `post_compact_only` / `keep_pre_compact`）与空操作的 `skip_pre_boundary_metadata`，只保留 `confirmed` 与逐条的 `skip_file_history_snapshots`；`read_events` 的文档改为「返回落盘顺序的原始条目，不做视图重放」。
  - 新增 `read_events_stream(target, params: ReadStreamParams, chunk: ReadChunk)`：按落盘（追加）顺序读取原始条目，支持逐条过滤 / 区间 / `limit` / 方向；`ReadChunk` 支持 `Single` / `Batch(n)` / `Bytes(n)` / `Full`（`Bytes(0)` 等价于不设字节上限）。两个 trait 的方法都是必需方法，契约只声明、零实现。
  - branch 形态的会话（首行是基线指针）不支持流式读取，后端返回 `BackendError`；`read_events` 仍会解析基线。
- 本仓：
  - `read_events` 改为 `read_all_events`（流式 `Full` 全读 + branch 基线拼接）+ 逐条过滤 / 截取，不再重放；
  - JSONL 后端实现真正的流式读取：正向 `BufReader`（1 MiB）逐行；反向从文件尾部按 1 MiB 块回扫、块内从右往左切行；生产者 `spawn_blocking` + 容量 2 有界通道；
  - `op` 重放从 `transcript_jsonl/replay` 移到 `session/replay`（`ReplayOptions { keep_dead_branches, keep_pre_compact }`，去掉 `post_compact_only`）；展示 / 搜索 / 恢复 / 分支 / 导出 / 摘要等读取点在拿到原始条目后按各自语义重放；
  - fork 的「从压缩边界复制」仍在转录侧：`last_compact_index` 与 `fork_tail_from_compact` 属于记录复制，不是视图重放。

## Capabilities

### New Capabilities

- `session-transcript-stream`：转录原始条目的流式读取（有界缓冲、entry 粒度分批、正向 / 反向）与视图重放的职责归属

### Modified Capabilities

（无已发布的 openspec/specs 条目；转录端口的读取语义由本变更调整）

## Impact

- 契约仓：`crates/context-management-contracts/src/transcript/transcript/{api,stream,types}.rs` 与测试替身 `tests/transcript_path.rs`（CodeAgentContracts!168，只含声明）。
- 本仓：`crates/core/contracts/context-management-contracts/src/transcript/stream.rs`（分块换算与内存流）；`session-management` 的 `session/replay.rs`（从 `transcript_jsonl/replay.rs` 移入）、`session/{display,queries,search,lifecycle,fork}.rs`、`session_export/export.rs`、`context_recap/context_recap.rs`、`transcript_jsonl/{stream,store,format,store/fork}.rs` 与各测试替身。
- 依赖：契约 !168 已合入（`480308e`），本仓 `Cargo.lock` 已刷新到该提交；契约先于本仓合入的先后关系见 design「交付顺序」。
- 数据与兼容性：不改落盘格式；`read_events` 返回原始条目（含 `op`、压缩/回退边界），视图语义由会话层重放，消息视图与既有行为一致。
