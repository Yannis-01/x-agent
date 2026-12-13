# Design

## Context

SessionApi 提供项目下完整会话目录。模型请求分结构化和内核两条路径，重试层可以吞掉第一次错误。

### 横切约定

策略: 自主设计
参考源: 无

- 仅写可持久化会话下的 llm/requests.jsonl.gz。普通 tracing、公共事件与 HTTP 请求头均不参与。
- 以调用时的 AdapterCall 和合并后的控制项为准。保持现有流、取消、重试与认证语义。
- 没有外部查看器协议要求，delta 采用 RFC 6902。所有时间以 UTC 记录。

### 知识路由

tags: [async]
routed_skills: [rust-async]

## Goals / Non-Goals

能按会话还原每次尝试和错误、中断。无会话请求、全局历史清理、凭据采集与上游报文字节复刻不在范围内。

## Decisions

### 文件结构

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| cac-llm/src/plugin/request_log.rs、cac-llm/src/request_log/、cac-llm/tests/ | 服务、投影、异步写入、回放测试 | specs/llm-request/spec.md::Session files | 1 |
| cac-llm-contracts/{Cargo.toml,src}、cac-llm/{Cargo.toml,src,tests}、model-custom/{Cargo.toml,src/retry.rs,tests/unit/retry.rs} | 观测流与尝试 | specs/llm-request/spec.md::Attempts | 1 |
| Cargo.lock、bootstrap/{Cargo.toml,src,tests}、docs/model-inference-usage.md | 装配与说明 | specs/llm-request/spec.md::Session files | 1 |

### D1-1. 观测与隔离

模型域的 cac-llm-contracts 定义请求信息、尝试通知和 services::RequestLog 槽。cac-llm 通过 Cordis 可选注入服务，model-custom 上报被重试隐藏的超时和下一次尝试开始。bootstrap 在会话服务就绪后挂载插件，直接调用 LocalService::model_inference 时按需解析该服务。调度器通过 BoundTurnRuntime 将同一服务注入已接纳的 Turn。LlmRequestPlugin 和 LlmRuntimePlugin 共用 cac_llm 的 L2 身份，独立管理生命周期。

会话服务后挂载，模型运行时可选注入。对已绑定会话检查持久化标志并取得路径。只在实际分发时开始记录，重试倒计时结束后再开始一次；每个逻辑调用保持同一 requestId。HTTP 收到非成功状态即暂存状态码，读取受限错误体后合并为一条记录，读取中断时保留状态码，取消和流被丢弃时保存已有块和用量，结束后不重复追加。请求身份不从客户端拼接路径。

### D1-2. 写入与基线

有界队列只尝试入队，单写线程执行 JSON 投影、比较、gzip 与文件操作。队满和 I/O 错误不传播到推理。退役或进入只读恢复时停止接收并排空。写入前向会话服务复核存活、持久化标志和完整路径，追加时仅创建 llm 子目录。每条独立 gzip member。按目录、agentId、querySource 保持有限基线，成功追加后更新。数组追加使用 add，缩短时比较差量与全文。重启、轮转、文件长度或身份变化后从 full 开始。每会话滚动一秒最多十条。5 MiB 轮转，保留三份历史；已有文件达 50 MiB 时只接收 64 KiB 以内的记录，压缩后追加不能超过 100 MiB，已超限文件在下次写入前轮转。

## Risks / Trade-offs

记录可能包含敏感上下文。限制文件权限并尊重会话禁用持久化设置。队列饱和、强制退出或文件系统故障时允许丢失记录。

## Test Design

### 测试策略

使用临时目录、多 member 解码、构造流和独立字面量断言。

### Spec → Test 映射

| 行为 | 前置 | Test Function | Type | 期望值 |
|---|---|---|---|---|
| 开关 | 未设置、空、yes、0、false、no、off | ut_switch | ut（内部） | 前三项启用，其余关闭 [specs/llm-request/spec.md:9-14] |
| 追加与隔离 | 重复消息再追加、切换 agent | sdv_session_records | sdv | full、diff 后新 agent 为 full [specs/llm-request/spec.md:16-18] |
| 失败与取消 | HTTP 429、重试、输出后取消 | sdv_attempts | sdv | 同 ID 的 1/error、2/abort [specs/llm-request/spec.md:24-27] |
| 轮转与限制 | 11 条，5/50/100 MiB | ut_limits_and_rotation | ut（内部） | 第 11 条丢弃，新卷 full，大文件限制 [specs/llm-request/spec.md:19-21] |
| 故障隔离 | 队列已满、连续两次向普通文件下写入，随后写入可用目录 | ut_fail_open | ut（内部） | 满队列立即返回，两次写失败后计数为 2，后续记录成功 [specs/llm-request/spec.md:9-11] |
| 运行时装配 | 通过会话模型服务请求回环上游并关闭宿主 | sdv_model_request_file_survives_service_shutdown | sdv | 默认生成一条 full，关闭开关时无文件，上游均收到请求 [specs/llm-request/spec.md:9-18] |

## Review Focus

1. 切换 agent 后首条必须独立回放。
2. 一秒内第 11 条不能推进差异基线。
3. 429 后重试取消不能重复追加错误或中断。
4. 输出后丢弃流需保留部分内容。
5. 不可写目录或满队列不能阻塞推理。
