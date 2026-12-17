## ADDED Requirements

### Requirement: Local token counting keeps only what estimation needs

本地 GLM4 BPE 计数器 SHALL 只保留估算需要的 ranks 索引与预分词正则，不构建 `decoder` 或 `sorted_token_bytes` 等仅供解码/不稳定编码使用的结构。

#### Scenario: GLM4 vocabulary is built compactly

- WHEN 首次对 GLM4 族模型做本地精确计数
- THEN 构建单个 arena 与按 hash 排序的 `(hash, offset, rank)` 索引，常驻内存不超过词表文本与索引的实际需要

#### Scenario: Counting matches the reference implementation

- WHEN 对任意文本计数
- THEN token 数与 tiktoken-rs 的 `encode_ordinary` 结果相同

### Requirement: Compact encoder falls back instead of failing

紧凑编码器在预分词出错、词表缺条目或合并结果不可查时 SHALL 返回不可用信号，由上位回退采样加权粗估，而不是 panic 或给出错误的精确值。

#### Scenario: Missing vocabulary entry degrades the estimate

- WHEN 合并产生的段不在词表中
- THEN 本次计数返回不可用，调用方切换到采样加权粗估
