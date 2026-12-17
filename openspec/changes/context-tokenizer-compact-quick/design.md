## Context

`context_token_meter/tokenizer.rs` 目前对三个词表族都用 `tiktoken_rs::CoreBPE`：

- GLM4：解压内嵌 `glm4.tokenizer.gz`，解析 `<base64 token> <rank>` 行后 `CoreBPE::new`；
- o200k / cl100k：`tiktoken_rs::o200k_base()` / `cl100k_base()`。

`CoreBPE` 的字段是 `encoder: HashMap<Vec<u8>, Rank>`、`decoder: HashMap<Rank, Vec<u8>>`、`sorted_token_bytes: Vec<Vec<u8>>`，并在构造时把三者全部建好。估算只用 `encode_ordinary`：按 `GLM4_PATTERN` 预分词，逐 piece 命中 `encoder` 或做 BPE 合并。

## Decisions

- **只对 GLM4 换实现。** 内嵌词表由本仓解析，可以自行决定索引布局；o200k/cl100k 的词表串在 tiktoken-rs 内部未公开，改动需要 fork 依赖，超出本次范围，作为后续跟进。
- **索引按 hash 排序，而不是沿用 `HashMap<Vec<u8>, Rank>`。** 桶宽从 32 B（`Vec` 24 B + rank 4 B + padding）降到 12 B（`hash`/`offset`/`rank` 各 4 B），且 arena 按索引顺序紧邻存放 `token 字节`，第 `i` 条的字节范围是 `arena[offset_i..offset_{i+1}]`，长度不单独存。151,329 条 → arena 约 0.96 MiB + 索引约 1.8 MiB。
- **hash 用 FxHasher 截断到 u32。** 151,329 条落在 2^32 上期望 2~3 次碰撞，查找时对相同 hash 的连续条目逐条比较字节，可正确处理碰撞；不引入新依赖（`rustc-hash` 已在依赖里）。
- **BPE 合并按 tiktoken 的堆式实现移植。** 用 `State` + 最小堆（rank 小者优先，同 rank 取较小起点）复现 `_byte_pair_merge_large` 的合并顺序；实测与 tiktoken 的 O(n²) 实现等价（单测覆盖长短 piece）。计数时不物化 token 序列，只累计合并后的段数。
- **失败语义保持。** 预分词正则出错、单字节缺 rank、合并后的段不在词表内时返回 `None`，由 `text_tokens` 回退采样加权粗估；不 panic（tiktoken 原实现在这些情况下会 panic 或 unwrap）。
- **正则只留一份。** 紧凑编码器持有 `Mutex<fancy_regex::Regex>`，替代 tiktoken 的 128 份 TLS clone；计数量级下锁竞争可忽略。

## Risks

- 计数与 tiktoken 参考实现不一致：由等价性单测覆盖（真实语料 + 2000 条随机串 + 长 piece），失败即回归。
- BPE 合并的边界细节（合并顺序、相同 rank 的取舍）容易偏差：移植时保持与参考实现相同的比较器，并用「逐条 token 序列」而不只是总数做抽样比对。
- 构建峰值内存：解析后先在内存里收集条目再排序，峰值约 9 MB（现状约 13 MB），构建完成后回落到约 3 MB。

## Validation

- `cargo test -p codeagent-plugin-session-management`：紧凑编码器与 tiktoken 参考实现的等价性单测；既有 `codeagent_context_token_meter` 集成测试不改口径。
- `cargo clippy -p codeagent-plugin-session-management --all-targets -- -D warnings`、`cargo fmt --check`。
- `python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`。
- 人工核对：dump 中三块合计 19.96 MiB 的表 + 三份 token 字节，替换后应为单份 arena + 索引（约 3 MiB）。
