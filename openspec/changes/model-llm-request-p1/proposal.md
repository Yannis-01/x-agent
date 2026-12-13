# Proposal

## Why

Rust 会话缺少逐次模型请求的本地记录，现有统计无法区分重试前的 HTTP 错误和取消时已产生的内容。

## What Changes

在 `cac-llm` 内增加默认启用的 `LlmRequestPlugin`，复用现有 `cac-llm-contracts`，按会话异步追加压缩请求、差异、错误和中断记录。保留主调用、子代理和辅助调用的来源。沿用 3.x 开关与文件名。

## Capabilities

### New Capabilities

- `llm-request` 记录模型调用尝试，限制写入速度、内存与单文件大小。

### Modified Capabilities

无。

## Impact

影响模型运行时、重试、HTTP 传输观测、宿主装配与会话本地存储。包含提示词和工具内容的会话文件应当按私密数据管理。无公共 HTTP 或 SSE 变更。
