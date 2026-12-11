# 跨重启派发台账（dispatch ledger）设计

- 日期：2026-12-10
- 模块：`crates/core/plugins/execution-and-scheduling/agent-coordination`
- 关联：子代理恢复（`session.subagent_recovery_list` / `session.resumeSubagent`）、`subagent/14-status-and-todo.md` 的跨重启 TODO

## 1. 背景与目标

当前派发台账（`DispatchGate` 里的 `DispatchRecord`）只存在于进程内：进程重启后台账消失，`resume_stopped` 与 `batch_recover` 一律按 `SessionRecordMissing` 拒绝（原设计 N10）。子代理的会话转录（jsonl）本身已经由 session-management 持久化，重启后可以 `open_session` 恢复，因此真正缺的只是“这个子代理是谁派的、用什么参数跑的、上次停在哪”。

目标：

1. 进程重启后，能从磁盘恢复派发记录，`query_recovery_candidates` 能列出被中断/失败的子代理，`resume_stopped` / `batch_recover` 能在既有子会话上继续执行。
2. 不把提示词写进台账；恢复依赖子会话转录 + 运行参数快照。
3. 内存不常驻历史：终态记录落盘后立刻从内存删除；重启不预热。
4. 每个主会话最多保留 20 条**终态**台账记录；`Pending` / `Running` 永不淘汰。
5. 现有 `meta.json` 保持原样，永久保留、不参与淘汰、不进 API。

非目标：

- 不做自动重试/自动治愈。恢复永远由调用方通过 `POST /subagent-recovery` 选择 `agentIds` 触发。
- 不改子会话转录格式，不新增任务输出文件。
- 不把台账做成跨进程共享存储（宿主按单进程使用数据目录）。
- 不把 `system_prompt` / `task_prompt` 落盘。

反目标：

- 不让台账成为运行状态或任务状态的第二事实源；运行状态仍归 `AgentRuntimeService`，任务状态仍归 Task 服务。
- 不因为台账写失败而让派发/终止/续命失败。
- 不在 API 里返回已经被淘汰的记录。

## 2. 现状

- 记录：`DispatchRecord { plan: DispatchPlan, status, terminating, submission_id, task_id, summary, error_type, created_at, updated_at, terminal_at }`，`plan` 含完整执行参数与提示词。
- 写入口：`ResultLayer` 的 `register` / `notify_terminal` / `classify` / `attach_submission` / `attach_task` / `begin_resume` / `claim_termination` / `release_termination` / `settle_background` / `rekey`，全部在 `DispatchGate` 的写锁内完成。
- 读：`get_result` / `list` / `wait_many` / `record` 都读同一份内存台账；终态记录不淘汰，进程退出才消失。
- 恢复候选：只取 `Failed` 且 `error_type ∈ {rate_limit, api_error, no_response_requested}`；原实现还按“失败之后同父会话是否已有成功终态”把候选降为 `manual_retry`。
- 元数据：`agent-<id>.meta.json` 在子会话建好、`run_agent` 之前写一次，只含 `agentType` / `worktreePath` / `nestedAgentDepth` / `description`，是展示副本，不是台账。
- 失败分类：生产代码没有写入 `rate_limit` / `api_error` / `no_response_requested` 的路径；`record_failure` 写的是 `AgentCoordinationError::code()`（如 `runtime`），后台结算不写分类。因此当前候选在真实环境里基本恒为空。本设计把它列为前置依赖（§8）。

## 3. 方案选择与决策

| 方案 | 做法 | 取舍 |
|---|---|---|
| A. 启动预热 | 进程启动时扫描全部台账，灌回内存台账 | 查询路径零改动，但违背“内存不常驻历史”；记录多时启动变慢；仍然需要淘汰 |
| B. 每父会话一个文件 | `subagents/ledger.json` 数组，最多 20 条 | 淘汰/候选只需读一个文件；但按 agent id 续命/查询要先知道父会话（端口只给 agent id），且每次更新重写整个文件，需要父会话级写锁 |
| C. 状态进文件名 | `agent-<id>.<status>.ledger.json`，候选只扫 failed | 扫描最省；但状态迁移要靠重命名，旧名残留/崩溃窗口难对账；续命仍要按 id 找文件；文件名成为状态机 |
| **D. 全局目录 + 每 agent 一个稳定文件 + 懒回读（采纳）** | `_ledger/agent-<id>@<parent>.ledger.json`，状态在正文；终态写盘后删内存；查询/候选/续命按需读盘 | 按 id 与按父会话都只读目录名；单文件独立原子写，无全局重写；代价是全局目录需要列举，文件数随“所有会话保留的记录”增长（20 条/会话） |

放弃 A/B/C 的核心理由：A 不满足“不常驻内存”，B 解决不了按 id 定位，C 把文件名变成状态机且收益只在扫描成本（实际规模下扫描不是瓶颈）。D 保留“稳定文件名 + 正文状态”，后续如果目录规模变大，可以换成“按父会话分目录 + agent→parent 索引”，不影响记录格式。

### 3.1 决策

| # | 决策 | 理由 |
|---|---|---|
| D1 | 每 agent 一个文件，统一放全局台账目录：`{session_data_root}/_ledger/agent-<id>@<parent>.ledger.json` | 文件名同时承载 agent id 与父会话：按 id 直接定位（续命/查询），按父会话过滤（候选/列表/淘汰）只读目录名。两个标识都是 UUID 形状，`@` 不会出现在其中 |
| D2 | 每个主会话最多 20 条**终态**记录（按投影后的有效状态计数）；本进程内存里的活记录不计入、永不淘汰 | 崩溃遗留的 `Pending`/`Running` 先投影成 `Terminated` + `process_crashed` 再计数，否则它们永远不会被回收。活记录由门控限制在每会话 10 条以内 |
| D3 | 淘汰优先级：`Completed`（`updatedAt` 最老）→ `Terminated`（最老，含进程中断）→ `Failed`（最老）；本进程 live 记录不参与 | 优先丢掉不能续命的历史，尽量保留可恢复的失败记录；活记录删掉会破坏终止/查询 |
| D4 | 内存只保留活跃记录；终态写盘成功后立即从内存删除；重启不预热 | 不常驻历史；大字段（plan/提示词）不随历史堆积 |
| D5 | 第一次落盘在“子会话已经建好”之后；`register` 只建内存记录 | 盘上 id 一定是最终 id：同步/后台 `agent_id = session_id`；继承型在 fork + rekey 之后才写，不需要临时键迁移 |
| D6 | 变更顺序：先 `classify`（写 `error_type`，状态仍未终态），再 `notify_terminal`（写终态并删内存） | 盘上不会出现“Failed 但没有失败分类”的中间态；候选不会误列 |
| D7 | 后台结算 `settle_background` 一次写全 `status` / `summary` / `error_type` | 后台目前不写分类，顺带补齐；它本来就是一次终态写 |
| D8 | 重启对账：读到不在本进程内存、且状态为 `Pending`/`Running` 的记录时，**投影**为 `Terminated` + `error_type = process_crashed`；不回写文件 | 不预热、不在读路径写盘；语义恒等，后续续命写入时会自然纠正 |
| D9 | 候选 = `Failed` 且分类已知，或 `Terminated` 且分类为 `process_crashed`；推荐等级统一 `recommended_retry` | 恢复永远由人工/调用方选择；原“自动治愈”比较只会让标签失真 |
| D10 | 所有台账变更经过一把全局异步写锁；读不加锁 | 判断与写在盘上重新原子化；20 条/会话规模下串行化成本可忽略 |
| D11 | `register` 不写盘；终态、分类、受理回执、任务编号可以直接写文件（必要时新建） | 会话没建出来就失败时没有可恢复对象；建好会话之后的任何一次写都能补出文件，允许新建让“首次写失败但仍跑完”的运行仍能留下终态 |
| D12 | 写失败：一次重试后记 WARN 并继续/丢弃；不阻塞派发、终止、续命 | 台账是旁路恢复能力，不能反向要求主流程成功 |
| D13 | `meta.json` 永久保留、不删、不参与淘汰、不进 API；淘汰只删 `ledger.json` | 元数据是子代理的长期档案，台账是短期恢复状态 |
| D14 | 不加共享缓存；`wait_subagents` 用调用内局部 map 冻结已终态结果 | 避免失效逻辑、避免把终态记录又请回内存 |
| D15 | 候选错误类型新增 `process_crashed`（本地契约枚举 + wire 映射） | wire 已有该值，用于表达“进程中断” |

## 4. 文件格式

路径：

```text
{session_data_root}/_ledger/agent-{agent_id}@{parent_session_id}.ledger.json
```

`session_data_root` 沿用插件配置（当前由 bootstrap 指向 `<data-dir>/projects`，见 §11）。目录不存在时用 `std::fs::create_dir_all` 建出，与 `metadata_store` 同一理由。

文件名同时承载两个标识：`resume_stopped` / `get_subagent_result` / `wait_subagents` 只拿到 agent id，按前缀扫描目录即可定位；`query_recovery_candidates` / `list_subagents` / 淘汰只拿到父会话，按 `@<parent>` 过滤文件名即可，不必先解析所有文件。目录是全局的，因此过滤/定位的目录项数量随“所有会话保留的记录数”增长，而不是随单个会话增长；20 条/会话的规模下可接受。

文件正文（camelCase，显式 DTO，不直接序列化内部类型）：

```json
{
  "version": 1,
  "agentId": "0b6f...",
  "parentSessionId": "9a2c...",
  "parentAgentId": "9a2c...",
  "depth": 1,
  "form": "sync",
  "definitionName": "general-purpose",
  "agentType": null,
  "model": { "providerId": "openai", "modelId": "gpt-5" },
  "toolPolicy": { "allow": null, "deny": [] },
  "description": "review the parser",
  "status": "failed",
  "errorType": "rate_limit",
  "summary": "…",
  "submissionId": "sub_...",
  "taskId": null,
  "createdAt": "2026-12-10T12:00:00Z",
  "updatedAt": "2026-12-10T12:01:00Z",
  "terminalAt": "2026-12-10T12:01:00Z"
}
```

字段规则：

- `version`：格式版本；读取时大于 1 或解析失败按“损坏文件”处理。
- `agentId`：与文件名一致；恢复时重建 `DispatchPlan.agent_id`。
- `parentSessionId`：父会话；候选按它过滤，归属校验也用它。
- `parentAgentId`：父代理 id（`plan.parent_agent_id`）。调用方重建为 `CallerContext { session_id: parentSessionId, agent_id: parentAgentId, agent_type: None }`。
- `depth`：续命后再次派发时用于嵌套门控。
- `form`：列表展示。
- `definitionName` / `agentType`：重建 `AgentOptions.agent_name` / `agent_type`。
- `model` / `toolPolicy`：首次派发快照；续命沿用，不按当前定义重解析。
- `description`：列表展示。
- `status`：`pending` / `running` / `completed` / `failed` / `terminated`。
- `errorType`：失败分类；`process_crashed` 由重启投影给出。
- `summary`：终态摘要，读取时按 8000 字符截断口径使用。
- `submissionId` / `taskId`：展示与任务归属；重启后可能已失效，只用于查询/展示。
- `createdAt` / `updatedAt` / `terminalAt`：淘汰排序与展示用；`updatedAt` 取墙钟。

**不落盘**：`system_prompt`、`input.task_prompt`、`register_name`、`isolation`、`max_turns`、`permission_mode`。`terminating` 是纯内存认领，不落盘。

读取容错：

- `list_subagents` / `query_recovery_candidates`：单个文件损坏记一条固定 WARN 并跳过，不影响其余记录。
- `get_subagent_result` / `resume_stopped`：目标文件损坏返回 `AgentCoordinationError::Meta`（损坏不等于不存在）。

## 5. 生命周期

### 5.1 派发

1. 协调器 `register`：只建内存记录（`Pending`），用于门控/终止/查询的实时可见性。
2. 执行层建子会话：
   - 同步/后台：`create_child_session`；
   - 继承型：`fork_session` + 父链接校验 + `rekey`。
3. **第一次落盘**：在子会话建好之后、`run_agent` 之前，写 `Pending` 记录。继承型此时 `plan.agent_id` 已是子会话 id。
4. 受理后 `attach_submission`：更新 `submissionId`；文件不存在时按需新建。
5. 后台/继承型 `attach_task`：更新 `taskId`；文件不存在时按需新建。
6. 若在建会话之前失败：没有第一次写盘；`record_failure` 会走终态写并补出文件（状态 `Failed`），使失败尝试仍可查询；其会话不存在，续命时按 `SessionRecordMissing` 拒绝。

### 5.2 终态

1. 按 D6：先写 `errorType`（状态仍为 `Running`），再写终态 `status` / `summary` / `terminalAt`。
2. 终态写成功后立刻从内存删除该记录及其深度登记；父会话 `running` 计数照常由槽位回收。
3. 触发淘汰（见 §5.4）。
4. 失败路径的结算分类：协调器 `record_failure` 使用协调错误码（现有行为）；运行失败的具体上游分类由 §8 的前置映射提供。恢复层写入的稳定分类（`start_failed` / `run_failed` / `closing` / `faulted` / `cancelled`）继续保留，不构成候选。

### 5.3 续命

1. `resume_stopped` 先读记录（内存优先，其次磁盘），应用 §5.5 的重启投影。
2. 有效状态必须是 `Failed` / `Terminated`；否则 `Internal`。
3. 在写锁内把记录改成 `Running`、清 `terminalAt` / `summary`、清 `terminating`，写盘；记录留在内存。
4. `open_session(agent_id)`；用台账里的 `model` / `toolPolicy` / `definitionName` / `agentType` / 父身份重建 `AgentOptions`，`system_prompt` 传空（见 §11 的已知限制）。
5. `run_agent` → `wait_submission` → 按 §5.2 写终态并删内存。

### 5.4 淘汰

- 计数单位：**每个父会话、按投影后状态统计的终态台账文件数**；本进程内存里的活记录不计数、不淘汰；崩溃遗留的 `Pending`/`Running` 投影成 `Terminated` + `process_crashed` 后计数。
- 超过 20 时，按 D3 顺序挑最老的删文件；只删 `agent-<id>@<parent>.ledger.json`，不动 `meta.json`、不动子会话转录。
- 删除在终态写完成、写锁释放之后执行（尽力而为、幂等）；失败只记 WARN，下次再清。
- 淘汰后该标识对 `resume_stopped` 等同于“从未登记”，返回 `SessionRecordMissing`。

### 5.5 重启对账

- 判据：记录不在本进程内存中（内存只保留活跃记录），且磁盘状态为 `pending` / `running`。
- 投影：有效状态 = `Terminated`，有效 `errorType` = `process_crashed`；不回写文件。
- 该投影对 `get_subagent_result` / `list_subagents` / `query_recovery_candidates` / `resume_stopped` 一致生效。
- `resume_stopped` 接受这种记录；续命时把真实状态写回 `Running`，后续终态会覆盖投影。

### 5.6 读路径

- `get_subagent_result`：内存命中直接投影；否则读盘，缺失 → `AgentNotFound`，损坏 → `Meta`。
- `list_subagents`：合并“内存里的活跃记录”和“全局目录中该父会话的台账文件”，按 agent id 去重（内存优先），按 `createdAt` 排序；损坏文件跳过并 WARN。
- `wait_subagents`：每轮对未终态的 id 读内存/磁盘；调用内 `HashMap<AgentId, SubagentResult>` 保存最近观察，终态后冻结，不再读盘；超时返回当时的观察。
- `terminate`：内存优先，其次磁盘；有效状态已终态时幂等返回；缺失 → `AgentNotFound`。
- `query_recovery_candidates`：只读该父会话目录，按 §5.5 投影后过滤；不再比较 Completed 时间。
- `begin_resume` / 终止认领 / 后台结算：走写锁与 §5.2/§5.3 的写路径。

## 6. 并发与一致性

- **一把全局异步写锁**（`tokio::sync::Mutex<()>`，放在台账存储层）覆盖所有变更：第一次落盘、`classify`、终态、`attach_submission` / `attach_task`、`begin_resume`、`settle_background`、`claim/release_termination` 的内存认领。
- 锁内顺序：取台账锁 → 读内存/磁盘 → 判断 → 写盘 → 更新内存。**不允许持内存读锁跨 `await`**；内存 `RwLock` 只在同步片段里短暂持有。
- 读路径不加台账锁：磁盘写入是原子替换，读者只会看到旧文件或新文件；内存读写由既有 `RwLock` 保护。
- “首终态生效”与“续命占位”由台账锁 + 状态判断保证：迟到的终态通知在锁内读到已终态则不写；续命在锁内把记录改成 `Running` 后，旧运行的迟到通知读到非终态会写终态——这是现有语义的延续，需要测试覆盖。
- `terminating` 仍在内存；重启后丢失，按 §5.5 统一投影，不需要恢复认领。
- 淘汰在写锁外执行，允许与其它写入并发；删除按文件名与 `updatedAt` 选择，幂等。

## 7. 接口与行为变化

- `Subagent::query_recovery_candidates`：候选来源从“进程内”变为“磁盘 + 投影”；新增 `process_crashed` 类型；不再有 `manual_retry` 计算（统一 `recommended_retry`）。
- `Subagent::resume_stopped`：台账缺失条件扩展为“从未登记 / 已被淘汰 / 转录不存在”；重启后的 `Pending`/`Running` 可续。
- `Subagent::list_subagents`：契约文案从“全部子代理任务”改为“台账中保留的子代理任务”；淘汰后不再出现。
- `Subagent::get_subagent_result`：淘汰后返回 `AgentNotFound`。
- `Subagent::wait_subagents`：语义不变；实现加调用内局部缓存。
- `Subagent::terminate`：淘汰后返回 `AgentNotFound`；已有终态仍幂等。
- HTTP：两条恢复路由的路径、鉴权、错误码不变；候选响应可能出现 `errorType = "process_crashed"`。
- 本地契约 `RecoveryCandidateErrorType` 增加 `ProcessCrashed`；`http/recovery.rs` 映射到 wire 同名变体。
- 文档同步：`14-status-and-todo` 的跨重启 TODO、`01-overview` 的“仍未落地”、`05-components`、`07-data-model`、`08-interfaces`、`11-compatibility`、`Subagent` 契约注释、`SubagentMetadataStore` 的“只读副本”说明（明确 ledger 与 meta 的分工）。

## 8. 失败分类（已核实：本批不解决，单独跟进）

现状（逐项核对过代码）：**没有任何结构化字段能区分 `rate_limit` / `api_error` / `no_response_requested`**。

- `LoopError` 是 `{turn_id, phase, reason: LoopErrorReason, message, retryable}`，`AgentError` 是扁平枚举，两者都不携带 `ErrorCategory`；
- 模型层把 `ErrorCategory::Timeout | RateLimited` 统一折叠成 `LoopErrorReason::Transient`（`llm_request_invoke.rs`），唯一残留是自由文本 `message`；
- `LoopErrorReason` 是外部 `CodeAgentContracts` 的 `#[non_exhaustive]` 枚举，加一个 `RateLimited` 是跨仓契约变更；
- 结算点拿不到结构化报告：`execute_sync::project` 压成 `AgentCoordinationError::Runtime { detail }`，协调器只看到 `error.code()`，后台结算没有分类参数。

因此本批**不做 C8 映射**，只落地不依赖它的部分：

- 进程中断（`process_crashed`）候选与续命；
- 直接按 id 续命任一 `Failed` / `Terminated` 记录（不要求它是候选）；
- 候选过滤保留现有的三个上游分类与新增的 `process_crashed`；在 C8 落地前，上游失败通常不会写这三类，候选里自然只会出现进程中断。

跟进任务（单独提交）：给上游报告补结构化分类（外部契约或 `LoopError` 携带类别），再在 `execute_*` / 后台结算处写入；届时需要统一定义 `CancelledBeforeStart` / `NotProcessed(Closing)` 的归类，避免同步与后台两种形态给出不同候选行为。

## 9. 测试策略

单元测试（`tests/unit/subagent/ledger_store/...` 与 `recovery` 单元）：

- 文件路径、单段校验、目录创建；读写往返；损坏文件的跳过/报错口径。
- 内存删除：终态写成功后记录不再在内存；`list` / `get` 走磁盘仍可读。
- 淘汰：20 条终态上限；Completed → Terminated → Failed 顺序；`Pending`/`Running` 不淘汰；只删 ledger、不动 meta。
- 重启投影：`pending`/`running` + 不在内存 → `terminated` + `process_crashed`；可续。
- 并发：两个终态通知只有第一个写入；续命占位与迟到终态不互相覆盖；写失败重试一次后 WARN。
- `wait_subagents` 局部缓存：终态后不再读盘（用带计数的 fs 替身断言）。

集成测试（`tests/subagent_lifecycle.rs` 或新文件）：

- 同一临时目录、两个插件代次模拟重启：代次 A 派发 → 失败/终止 → 终态写盘、内存删除；代次 B 无预热 → 候选列出 → `resume_stopped` 成功 → 新终态覆盖。
- 崩溃模拟：代次 A 留下 `running` 文件 → 代次 B 投影为 `process_crashed` 候选 → 续命成功。
- 淘汰：写入第 21 条终态 → 最老的被删 → 其 `resume_stopped` 返回 `SessionRecordMissing`，`list` 不出现。
- 继承型 fork：落盘发生在 rekey 之后，文件名是子会话 id；fork 失败不产生文件。
- 后台结算：一次写全 `status` / `summary`（分类入参已预留，C8 落地后传入）；当前后台失败不会被列为候选。

HTTP 测试：

- 候选响应包含 `process_crashed`；恢复接口对中断记录能受理。
- 现有 401/403/503/400 与空台账 `[]` 行为不变。

## 10. 迁移与回滚

- 现网没有 ledger 文件；首次升级后从空开始，不迁移任何内存/旧数据。
- `subagents/` 下未知文件被读取路径忽略；回滚只需删除 `agent-*.ledger.json`，`meta.json` 与转录不受影响。
- 若未来 `SessionDataDirectory` 换成真实 `get_session_data_dir`，只替换目录端口；台账文件名与内容不变。

## 11. 已知限制与未决

1. **`system_prompt` 不落盘**：续命重建的 `AgentOptions.system_prompt` 为空。正常运行路径下系统提示来自上下文组装（`context_assembly_invoke` 优先使用 snapshot），不受影响；在没有 `ContextService` 的宿主里，恢复出的子代理会缺少定义提示词。需在文档中写明，或以后按 `definitionName` 重解析定义。
2. **目录仍是 mock**：台账根是插件配置的 `session_data_root/_ledger`（bootstrap 当前给 `<data-dir>/projects`），与真实会话目录 `.cac/projects/<sanitized>/<sid>` 不一致；接入 `get_session_data_dir` 后需要决定台账是继续独立目录还是随会话目录，`TODO(session-data-dir)` 仍有效。
3. **淘汰窗口**：同一会话在父级读取结果之前完成 20 条更新时，刚写下的记录理论上可能被挤掉；可选缓解是“终态时间在 N 秒内不淘汰”（会短暂超过 20），本设计默认不加，待产品确认。
4. **写失败可能丢恢复能力**：一次重试后 WARN；磁盘上可能残留 `running` → 重启投影为 `process_crashed`，终态/摘要丢失。
5. **时钟**：淘汰按墙钟 `updatedAt`；时钟回拨可能改变“最老”的顺序。
6. **台账与转录生命周期不一致**：`cleanupPeriodDays` 删除子会话转录后，台账仍可能列出这条记录，续命会因 `open_session` 失败而报 `SessionRecordMissing`。标 TODO：候选读取时可选地确认会话存在。
7. **单进程假设**：全局文件台账默认同一数据目录只有一个宿主进程；若允许并发进程，需要文件锁或按进程分目录。
8. **失败分类（§8）不在本批**：上游失败在补上结构化分类之前通常不会出现在候选里；进程中断（`process_crashed`）与直接按 id 续命已经可用。
9. **全局目录的扫描成本**：按 id 定位与按父会话过滤都要列举全局目录（文件数 = 所有会话保留的记录数）。20 条/会话的规模下可接受；如果单目录文件数上万，需要改成按父会话分目录 + 一个 agent→parent 索引。
10. **进程中断的终态信息丢失**：投影只能给出 `Terminated` + `process_crashed`，上次运行的摘要/失败分类无法从文件恢复（除非写入过）。
