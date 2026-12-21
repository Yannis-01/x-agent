# Agent协同 · 子代理设计：可观测与 DFX

> 本文是 [Agent协同 · 子代理（Subagent）设计](../subagent.md) 的一部分，包含原设计文档的第 3.1.6.7、3.1.6.8 节。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 3.1.6.7 可观测设计

> **实现状态（2026-12-15）**：日志统一使用 target `codeagent_agent_coordination`
> （由插件以常量 `LOG_TARGET` 导出），与 `codeagent_agent_runtime` 同写
> `logs/core.log.<UTC 日期>`，非终端模式下也按白名单输出到 stderr。当前只覆盖失败诊断（WARN/ERROR，
> 另有隔离工作副本收尾的两条 INFO）；下表中「派发记录 / 终态记录 / 恢复记录」的 INFO
> 运行日志、审计 JSONL、span、指标与打点上报**均未落地**。

| 类别 | 内容 | 说明 |
|---|---|---|
| 日志 | 运行日志：子代理派发记录 agentId+sessionId+description+agentType+nestedDepth+form+关联taskId | 由可观测模块提供 API，本模块直接调用写入，级别 INFO |
| 日志 | 运行日志：子代理终态记录 agentId+sessionId+status+durationMs+toolCalls+summary | 由可观测模块提供 API，本模块直接调用写入，级别 INFO |
| 日志 | 运行日志：恢复记录 sessionId+candidateCount+recoveredCount+failedCount | 由可观测模块提供 API，本模块直接调用写入，级别 INFO |
| 日志 | 审计日志：恢复接口调用记录 method+path+sessionId+agentIds+result+timestamp | 由可观测模块提供 API，本模块直接调用写入 audit JSONL |
| 日志 | 错误日志：Rust panic/IO 异常/门控拒绝/工作区创建失败记录原因与上下文 | panic 由 worker 边界收敛为 `WorkerFaulted`/`InstanceFaulted` 后记录；级别 ERROR；属性不含提示词、模型响应、文件内容与工具参数/输出 |
| 日志 | 告警日志：子代理元数据写入失败 agentId+稳定错误码 | 级别 WARN；元数据是旁路事实，写失败不改写派发结果（`SubagentMetadataStore::write_metadata` 的失败只留这一条）；属性不带本机路径、文件内容与任务描述 |
| 日志 | 告警日志：子代理终态回写元数据失败 agentId+稳定错误码 | 级别 WARN；先读回再写，读失败与写失败各留一条固定文案；台账里的终态已经成立，元数据写不进去不改写结果 |
| 日志 | 告警日志：`session.children` 跳过无元数据/损坏元数据会话 agentId | 级别 WARN；只带子代理标识与稳定错误码，不带路径与文件内容 |
| 遥测 | 子代理派发 span=subagent.dispatch，携带 agentId/sessionId/type/nestedDepth/form/latency | 接入 OpenTelemetry，首期全量采样；通过 OTLP 上报 APM |
| 遥测 | 子代理执行 span=subagent.execute，携带 agentId/form/durationMs/toolCalls | 接入 OpenTelemetry；执行耗时 P99 > 2min 告警（可能应转后台） |
| 遥测 | 子代理恢复 span=subagent.recovery，携带 sessionId/candidateCount/recoveredCount/latency | 接入 OpenTelemetry；恢复失败率 > 20% 告警 |
| 指标 | subagent.dispatch.qps（10s 上报）、subagent.dispatch.latency P99 | P99 > 100ms 告警（派发门控过慢） |
| 指标 | subagent.nested_depth.max、subagent.concurrency.current | nested_depth.max 接近 5 告警；concurrency.current 接近 10 告警 |
| 指标 | subagent.terminal_rate（按状态分：completed/failed/terminated） | failed_rate > 30% 告警（可能限流或配置问题） |
| 指标 | subagent.recovery.success_rate、subagent.recovery.candidate_count | success_rate < 50% 告警；candidate_count > 10 告警（频繁中断） |
| 指标 | subagent.notification.budget_usage | budget_usage 接近硬上限告警（通知过多） |
| 打点上报 | 子代理派发行为上报 sessionId+agentType+nestedDepth+form+status+latency+taskId | MQS 异步上报，失败落本地文件定时重投；脱敏后入湖 |
| 打点上报 | 子代理恢复上报 sessionId+candidateCount+recoveredCount+failedCount+reasons | MQS 异步上报；用于检测中断恢复场景 |
| 打点上报 | 继承型 fork 上报 sessionId+workspaceCreated+hasChanges+workspaceRetained | MQS 异步上报；用于检测继承型使用模式与工作区清理情况 |

---

## 3.1.6.8 DFX 设计

| DFX 维度 | 设计要点 | 实现方式 |
|---|---|---|
| 性能 | 子代理派发热路径 P99 < 50ms | Rust 原生性能 + 派发门控用 `AtomicU32` 计数 + `RwLock` 读多写少 |
| 性能 | 代理定义缓存避免频繁读盘 | 项目级 `AgentDefinition` 用 `Arc` copy-on-write，定义文件变更后重新加载 |
| 性能 | 子代理任务表查询 O(1) | `HashMap<AgentId, SubagentTask>` 直接索引 |
| 性能 | 事件发布零阻塞 | `ctx.emit` 与 SSE 映射是 fire-and-forget，发布失败仅日志记录，不阻塞主流程 |
| 性能 | 通知预算控制避免淹没父级 | 每轮 5 条/32000 字符，超出推迟到下一轮；硬上限 200 条/160000 字符 |
| 性能 | 同步转后台提示不影响主流程 | 约 2 秒提示，不强制切换；自动后台仅部署开启时生效 |
| 安全 | 权限逐次判定 | 子代理每次工具调用走 `PermissionDecision` trait；父级"已批准"不作免检依据 |
| 安全 | 后台子代理无界面权限处理 | 走自动决策钩子，无决定则拒绝，不得默认放行 |
| 安全 | 权限模式 6 档 | default/acceptEdits/bypassPermissions/plan/dontAsk/auto；定义显式声明优先，父级模式按规则继承 |
| 安全 | 子代理输出文件不跟随快捷方式 | 读取入口限定在会话输出目录（`TaskRuntimePort::output_ref` 给出的引用），不跟随无关快捷方式 |
| 安全 | 完成通知内容转义 | 通知内容必须做转义，防止子代理输出伪造通知结构 |
| 安全 | 终止操作校验归属 | 终止必须校验任务归属，避免跨会话或跨父级误杀 |
| 安全 | 隔离区不删除有未提交变更的目录 | 有变更时保留并返回路径，不删除 |
| 安全 | Rust 内存安全 | 所有权+借用检查编译期保证；worker 边界把 panic 收敛为 `WorkerFaulted`/`InstanceFaulted`；不使用 `unsafe`（除必要系统调用并注释论证） |
| 安全 | 恢复候选不自动触发 | 无 CLI 自动触发点，必须显式调用；防止误恢复 |
| 可靠性 | Rust panic 不传染 | panic 在 worker 边界收敛为 `WorkerFaulted`/`InstanceFaulted`，子代理按失败终态处理并清理实例，不传染调用方 |
| 可靠性 | 续命与恢复隔离 | 单个候选续跑失败记录失败原因，不影响其余候选 |
| 可靠性 | 会话结束批量清理 | Task 侧按会话清理任务与并发槽位（`TaskRuntimePort` 映射到真实注册表，`is_available()` 恒 `true`） |
| 可靠性 | 通知去重 | 同一任务只接受第一个终态，重复完成/失败不重复通知 |
| 可靠性 | 回退放弃不投递通知 | 被回退标记的任务不投递完成通知，但仍需关闭状态 |
| 可靠性 | 显式请求隔离时工作区创建失败不回退 | 失败则任务失败并说明原因，不使用主工作区兜底 |
| 可维护性 | trait 抽象 + 依赖注入 | 上游依赖通过 trait 注入，便于单元测试 mock；五层内部 trait 解耦，便于独立演进 |
| 可维护性 | 错误类型结构化 | `thiserror` 派生 `AgentCoordinationError` 枚举，对外暴露结构化错误码 |
| 可维护性 | 测试覆盖 | 每个 trait 实现配套 `.spec.rs` 单元测试；覆盖路由优先级/门控/三态执行/通知去重/恢复等关键路径 |
| 可移植性 | 跨平台路径处理 | `dunce` 处理 Windows UNC 路径 |
| 可移植性 | 与 native workspace 一致 | 使用 `native/Cargo.toml` workspace 依赖版本，避免版本漂移 |

---

