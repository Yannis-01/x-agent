# Spec Delta

## Purpose

按会话记录模型请求，让开发者在本机重建每次尝试的输入、失败信息及被中断时已经生成的部分内容，避免推理等待落盘。

## ADDED Requirements

### Requirement: Session files
The plugin SHALL asynchronously append independent gzip JSON lines under the persistent session directory without propagating storage failures.

#### Scenario: 开关
- **WHEN** CODEAGENT3_LLM_REQUEST_LOG is set to 0, false, no or off (case insensitive, per user request)
- **THEN** no records are written
- **AND** other values and an unset variable enable logging by default

#### Scenario: 追加与隔离
- **WHEN** a session issues repeated requests including different agents and query sources
- **THEN** llm/requests.jsonl.gz contains full params per initial key and subsequent replayable diff records or smaller full records

#### Scenario: 轮转与限制
- **WHEN** writes exceed the burst or file thresholds
- **THEN** the writer limits bursts to ten records per second, rotates at 5 MiB with three backups, restricts large records at 50 MiB and caps the compressed file at 100 MiB, rotating oversized files before resuming

#### Scenario: 会话删除和只读恢复
- **WHEN** a pending write outlives the session or its original directory
- **THEN** the writer skips the stale destination
- **AND** entering read-only recovery retires the recorder and drains the queue

#### Scenario: 活动文件等长替换
- **WHEN** another file of the same size replaces the active file
- **THEN** the next request starts with full parameters

### Requirement: Attempts
Each attempt SHALL include timestamp, requestId, sessionId, querySource, attemptNumber and an available agentId.

#### Scenario: 失败与取消
- **WHEN** an upstream HTTP error is followed by a retry and cancellation or stream drop
- **THEN** the first attempt has an error with status, message and body and the second has an abort with reason, usage and partialContent

#### Scenario: 响应头到达后中断和重试
- **WHEN** the error body read is dropped or a retry hides a timeout
- **THEN** the recorder preserves the HTTP status or timeout against the original attempt number
