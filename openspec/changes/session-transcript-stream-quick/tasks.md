## 1. 契约仓：流式读取声明与读取职责收敛（CodeAgentContracts!168）

- [x] 1.1 `transcript/transcript/stream.rs` 只声明 `ReadChunk`（Single / Batch / Bytes / Full）、`ReadStreamParams`、`BoxEntryStream`
- [x] 1.2 `ReadOptions` 删除 `keep_dead_branches` / `keep_all_leaves` / `post_compact_only` / `keep_pre_compact` / `skip_pre_boundary_metadata`，只保留 `confirmed` 与 `skip_file_history_snapshots`
- [x] 1.3 `TranscriptApi` 与 `TranscriptStoreBackend` 声明必需方法 `read_events_stream`；`read_events` 文档改为「返回落盘顺序的原始条目，不做视图重放」；后端 `Arc<Self>`、`'static`
- [x] 1.4 契约仓测试替身补必需方法；`cargo fmt` / `clippy` / `doc` / `cargo test -p context-management-contracts` 通过

## 2. 本仓：转录只读原始事件 + 会话层重放

- [x] 2.1 本地契约层 `src/transcript/stream.rs`：`ReadChunkExt`（条目数 / 字节双上限）、`chunked_entries_stream`、空流 / 错误流
- [x] 2.2 JSONL `stream.rs` + `format::scan_line_tags`：正向 `BufReader`（1 MiB）逐行；反向 1 MiB 块回扫、块内从右往左切行；超长行跨缓冲/跨块拼接（含文件首行）；首行格式校验与旧格式探测；branch 转录拒绝流式读取；`spawn_blocking` + 容量 2 有界通道；`select` / 跳过快照按顶层 `type` / `subtype` 解析前剔除
- [x] 2.3 `JsonlStore::read_all_events`：`probe_head` 探测格式/分支后流式 `Full` 读完自身文件（`select` / 跳过快照下推），branch 形态拼父会话基线；`read_events` 做其余过滤 / 截取，不再重放
- [x] 2.4 `op` 重放从 `transcript_jsonl/replay.rs` 移到 `session/replay.rs`，`ReplayOptions` 去掉 `post_compact_only` / `keep_all_leaves`
- [x] 2.5 各读取点接入重放：展示 / 搜索（`keep_pre_compact`）、恢复 / 分支 / recap（默认）、导出（`keep_dead_branches + keep_pre_compact`）、init 读取（`SessionInit` 过滤）、元数据（原始读取）
- [x] 2.6 fork 的「从压缩边界复制」留在转录侧：`last_compact_index` 在 `format.rs`、`fork_tail_from_compact` 在 `store/fork.rs`
- [x] 2.7 测试替身 `InMemoryBackend` 改为原始读取；重放用例迁到 `tests/unit/codeagent/session/replay/`

## 3. 验证与交付

- [x] 3.1 本地契约 14 例、JSONL 扫描 22 例 + 格式行内判别 3 例、会话重放用例、`codeagent-plugin-session-management` 单元 1229 例 / 集成 547 例（1 例 `worktree_hooks_*` 环境性失败，基线同样失败）/ 插件 149 例通过；hook-management 测试目标编译通过；`rustfmt` / `clippy` / `rustdoc` 改动文件无新增告警
- [x] 3.2 JSONL 契约测试改为原始条目断言（含 op / 边界 / 旧消息）；重放语义由 `session/replay` 单元测试与展示 / 恢复 / 导出集成用例覆盖
- [x] 3.3 契约 PR 与 Core PR 已创建（契约 !168 先以 WIP 分开检视，合入顺序见 design「交付顺序」）
- [x] 3.4 契约 !168 合入后：rebase 到当前 master、刷新 `Cargo.lock` 到契约 master（480308e）、去掉 WIP 转正式并重跑全套测试与黑盒
