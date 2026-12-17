# Proposal

## Why

`LocalTokenizer::build_glm4` 用 tiktoken-rs 的 `CoreBPE::new` 构建内嵌 GLM4 词表。`CoreBPE` 会同时持有 `encoder`、`decoder` 和 `sorted_token_bytes` 三份结构，而估算链只调用 `encode_ordinary`；`decoder` 只在 decode 时使用，`sorted_token_bytes` 只在 `encode_with_unstable` 时使用，本仓都不需要。

实测 2026-12-16 的 codeagent 进程 dump：同一个进程里 GLM4 词表常驻约 30 MB——`encoder` 表 8.25 MiB、`decoder` 表 8.25 MiB、`sorted_token_bytes` 3.46 MiB，再加三份 token 字节副本（每份约 151k 个堆块）。而词表资产本身只有 1.1 MB（gzip）/2.5 MB（文本），大头是 262,144 桶 × 32 B 的索引表与三份重复字节，占该进程 75 MB 私有提交的四成。

## What Changes

- 新增紧凑 BPE 编码器 `BpeEncoder`：token 字节集中放在单个 arena（约 0.96 MiB），索引按 hash 排序存放 `(hash, offset, rank)` 每条 12 B（约 1.8 MiB），只实现计数所需的预分词与 BPE 合并；GLM4 词表常驻从约 30 MB 降到约 3 MB。
- `tokenizer.rs` 的 `Built` 从固定 `CoreBPE` 改为「紧凑编码器 / tiktoken 参考实现」二选一：GLM4 走 `BpeEncoder`；o200k/cl100k 词表串未对外公开，继续走 tiktoken-rs，行为不变。
- 保持既有惰性构建、构建失败永久回退、`local_tokenizer_ready` 日志与 `vocabulary_len`（151,329）语义；`count` 在合并过程中遇到词表缺失时返回 `None`，由上层回退采样加权粗估，不 panic。
- 新增与 tiktoken-rs 参考实现的等价性单测：ASCII、CJK、代码、JSON、emoji、长 piece（≥100 字节）、随机串，逐条比较 token 数；并断言紧凑结构占用上界。

不改变对外的 token 数口径（等价性测试保证），不新增 crate、端口、事件或持久化格式。

## Capabilities

### New Capabilities

- `context-token-meter`: 本地 token 估算链的词表构建、计数口径与回退策略。

### Modified Capabilities

无；仓内尚无已归档的对应 capability。

## Impact

影响 `session-management` 的 `context_token_meter` 模块：新增 `bpe.rs`，改写 `tokenizer.rs` 的构建与计数路径，`Cargo.toml` 增加 `fancy-regex` 直接依赖（版本与 tiktoken-rs 内部一致）。公开 API、Cordis 服务、事件与持久化格式不变。
