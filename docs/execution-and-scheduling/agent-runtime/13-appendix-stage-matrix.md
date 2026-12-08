# AgentRuntime 设计附录：阶段时序、类型矩阵与生命周期速查

> 本文是 [AgentRuntime 详细设计 V1.3](../agent-runtime-design.md) 的一部分，包含原设计文档的 15.4、15.5、15.6 节。各章内容原样保留，章节编号沿用拆分前的设计文档。

### 15.4 阶段标注的总体时序

```mermaid
sequenceDiagram
    autonumber
    participant H as Host
    participant R as AgentRuntime
    participant G as AgentRegistry
    participant S as 会话插件
    participant I as AgentInstance
    participant W as RunWorker
    participant F as LoopFactory
    participant D as LoopHandle
    Note over H,R: 阶段① 实例：RunAgentRequest / AgentOptions → AgentContext；InstanceAcquisition → AgentInstance
    H->>R: runAgent(RunAgentRequest)
    R->>G: acquire_instance(sessionId)
    G-->>R: InstanceAcquisition::Live / Join / Create
    Note over R,S: 阶段② 会话：query → create/resume（Create 路径）
    R->>S: querySession(sessionId)
    S-->>R: SessionData?（exists / in_memory）
    R->>S: resumeSession / createSession
    S-->>R: SessionData
    alt Create 路径
        R->>R: AgentInstance::new（AgentContext + 常驻 worker）
    end
Note over R,G: 阶段③ 发布：creating 移除、entries 插入（map SessionId → AgentInstance）
R->>G: 锁内 remove(creating) + insert(entries)
    Note over R,W: 阶段④ 接纳：SubmissionId + AcceptedInput → 排队队列；空闲时 ActiveRun(Pending)
    R->>I: accept_input(prompt)
    I-->>R: RunAgentReceipt（Started / Queued）
    R-->>H: RunAgentReceipt
    Note over W,F: 阶段⑤ 执行：ActiveRun(Pending→Running) + LoopInput（由 AgentContext + ActiveRun 拼装）
    W->>I: 取队首 AcceptedInput
    W->>F: create(LoopInput)
    F-->>W: LoopHandle（写入 ActiveRun.loop_handle）
    W->>D: run()
    D-->>W: LoopReport
    Note over W,I: 阶段⑥ 结算：LoopReport → RunReport → SubmissionReport；settled_reports；ActiveRun 回收
    W->>I: settle_run
    Note over R,I: 阶段⑦ 控制与观测（贯穿）：AbortReceipt / AgentSnapshot / AgentError
    H->>I: handle.wait(submissionId)
    I-->>H: SubmissionReport
```

### 15.5 阶段—类型矩阵

| 阶段 | 产生 | 读取/消费 | 销毁/回收 |
|---|---|---|---|
| S0 启动与配置 | `RuntimeConfig` | — | 插件停用 |
| ① 实例 | `AgentInstance`、`AgentContext`、`AgentIdentity`、`CreationSlot`、`CreationTokens`、`InstanceAcquisition` | `RunAgentRequest`、`AgentOptions`、`RuntimeConfig` | 创建 future 结束即回收 slot；实例进入 `entries` |
| ② 会话 | `SessionData` | `SessionDelegate`、`SessionId` | 无（结果值即用即弃） |
| ③ 发布 | `entries` 映射项 | `CreationSlot`、`AgentInstance` | 无 |
| ④ 接纳 | `SubmissionId`、`AcceptedInput`、`RunAgentReceipt`/`RunDisposition`、`ActiveRun(Pending)`（空闲时） | `Prompt`、`AgentInstance` | 被 worker 取走；`QueueFull` 时拒绝 |
| ⑤ 执行 | `RunInput`、`LoopInput`、`ActiveRun.loop_handle`/`LoopHandle`、`LoopReport`→`RunReport`、`RunExit`、`ActiveRun(Pending→Running)`（排队输入首次取到） | `AgentContext`、`ActiveRun`、`LoopStatus` | `RunInput` / `LoopInput` 随调用结束；`LoopHandle` 随 `run()` 返回失效 |
| ⑥ 结算 | `SubmissionReport`/`SubmissionOutcome`/`NotProcessedReason`、`settled_reports` 条目 | `RunExit`、`ActiveRun(Finishing)` | `ActiveRun` 回收；`AcceptedInput` 已不在队列 |
| ⑦ 控制与观测 | `AbortReceipt`/`AbortDisposition`、`AgentSnapshot`/`AgentStatus` | `AgentHandle`、`AgentInstance` | 快照值即用即弃；完成记录按 TTL 回收 |

### 15.6 生命周期速查

| 对象 | 创建 | 销毁 | 跨 Run |
|---|---|---|---|
| `RuntimeConfig` | 插件激活 | 插件停用 | 是 |
| `AgentInstance` / `AgentContext` | 阶段① 创建者构造 | `Closed` 后释放 | 是 |
| `CreationSlot` / `CreationTokens` | 阶段① 发起创建 | future 完成、失败或取消 | 否 |
| `AcceptedInput` | 阶段④ 入队 | 被 worker 取走 | 否 |
| `ActiveRun` | 阶段④（空闲预建）/⑤（取队首新建） | 阶段④/⑤（启动前取消）或⑥（结算完成） | 否 |
| `RunInput` | 阶段⑤ `create` 前 | `create` 调用结束（内容已并入 `LoopInput`） | 否 |
| `LoopHandle`（`ActiveRun.loop_handle`） | 阶段⑤ `create` | `run()` 返回并结算 | 否 |
| `RunReport` | 阶段⑤ `LoopReport` 折算 | 阶段⑥ 写入 `SubmissionReport` 后 | 否 |
| `SubmissionReport` | 阶段⑥ | 完成记录 TTL | 是（可后查） |
| `AgentSnapshot` | 阶段⑦ 查询时现算 | 即用即弃 | 否 |
