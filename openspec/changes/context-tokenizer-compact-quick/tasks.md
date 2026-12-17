# Tasks

## 1. 紧凑 BPE 编码器

- [x] 1.1 新增 `context_token_meter/bpe.rs`：词表解析（base64 + rank）、按 hash 排序的索引与 arena、`Mutex<Regex>` 预分词
- [x] 1.2 移植 BPE 合并（最小堆 + `State`），实现 `count(text) -> Option<u64>`
- [x] 1.3 边界：单字节快表、缺 rank / 段不在词表 / 正则错误时返回 `None`

## 2. tokenizer 接线

- [x] 2.1 `Built` 改为 `Bpe` 枚举（紧凑 / tiktoken 参考），GLM4 用紧凑实现
- [x] 2.2 o200k / cl100k 保持 tiktoken-rs，行为与日志不变
- [x] 2.3 `Cargo.toml` 增加 `fancy-regex` 直接依赖（与 tiktoken-rs 同版本）

## 3. 测试与门禁

- [x] 3.1 等价性单测：真实语料（ASCII/CJK/代码/JSON/emoji/长 piece）+ 随机串，对比 tiktoken 参考实现
- [x] 3.2 结构上界：索引 + arena 字节数断言
- [x] 3.3 `cargo fmt --check`、`cargo clippy -D warnings`、crate 测试、`check_test_layout.py`、`check_plugin_boundaries.py`
