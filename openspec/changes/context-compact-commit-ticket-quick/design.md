## Context

压缩分三段：`compact_prepare`（轮次开始预生成摘要）、`compact`（主流程：候选生成 + 提交）、`compact_reactive`（续推询问与仅响应式模式接管手动压缩）。摘要生成与提交之间隔着模型调用，是一次长窗口的「读-算-写」；期间会话可能继续写入。C1/C21 要求这次写入必须能证明「摘要依据的仍是同一版内容」，C2/C22 要求接管失败的终态走正常返回值，C11 要求预备摘要命中后主流程知道下游是否还能撤销。

外部契约仓 CodeAgentContracts 已提供 `CommitTicket { operation_id, target_revision }` 类型，`PreparedLease` 也已引用它；本仓契约只缺「压缩结果携带票据」与「结果来源」两个字段。

## Goals / Non-Goals

**Goals**

- 摘要带票据：生成方记录「操作标识 + 生成时的会话修订」，提交方在写入前核对。
- 票据不一致时给出可诊断错误，而不是静默用最新修订提交。
- 接管失败不再走瀑布事件错误通道，改为决策变体；日志仍只记错误种类。
- 预备摘要结果带来源标记，主流程可判定下游撤销机会。
- 前缀 token 下限生效；计量失败不退化为「视为通过」。
- 复核结论：C7 的「租约命中跳 pass 2」在本仓现行形态下已由 `pre/compact` 拦截满足，不在引擎内另做实现。

**Non-Goals**

- 不新增引擎侧租约端口与「跳过 pass 2」分支（见 D7 的复核结论）。
- 不改外部契约仓；不改 wire DTO 与 HTTP 形状。
- 不实现请求来源资格、策略兼容守卫、媒体超限分支等其它 TODO（原因见 `prepare.rs` / `detect.rs` 的 NOTE）。

## Decisions

### D1 票据放在 `CompactionResult`，复用外部 `CommitTicket`

`CompactionResult` 增 `commit_ticket: Option<CommitTicket>`。字段可空：普通压缩引擎路径没有「生成时快照」，票据只在能拿到会话修订的生成方（手动接管、将来的预备租约）填写；提交步骤对空票据不做核对，保持既有 `COMMIT_RETRIES` 重试行为。

`CommitTicket` 复用外部契约已发布的类型，避免本仓再定义一份同名结构后迁移时出现两份。

**为何需要 / 迁移说明**（写进字段文档）：提交票据是「摘要与提交原子的证明材料」，`session_management` 契约迁回 CodeAgentContracts 时该字段与 `PreparedLease.ticket` 必须一起搬，否则两处票据会各说各话。

### D2 核对位置在提交重试循环内，每次写入前重新核对

```
for attempt in 0..=COMMIT_RETRIES {
    current = read revision
    verify(result.commit_ticket, current.revision)?   // 冲突在重试里也要核对
    replace(range, messages, expected = current.revision)
}
```

把核对放在循环内侧而不是循环之前，好处是重试路径同样受票据约束：一旦重试期间会话又写入，下一次迭代立刻以 `CommitTicketMismatch` 结束，不会出现「重试若干次后拿着过期摘要写成功」。

### D3 票据不匹配用新错误变体 `CompactError::CommitTicketMismatch`

现有变体都表达不了「票据过期」：`RevisionConflict` 是写入仲裁的瞬时冲突，`ValidationFailed(String)` 会带正文。新增单元变体让日志与回执只带错误种类，返回值里 `operation_id` 已能定位是哪一次压缩。

### D4 手动接管失败用决策变体，不再用错误通道

`CompactManualRequestedDecision` 增 `TakeoverFailed { error_code, reason }`：

- `error_code`：`aborted` 或失败码，进日志与 `compaction/ended.error`（与 `compact_error_kind` 同口径）。
- `reason`：错误种类名，主流程据此还原 `CompactError::Engine(reason)`；不带错误正文，避免把模型错误文本带进回执。

主流程 `ask_manual_requested` 保留 `compact_manual_takeover_failed` 日志（只记 `error_code`）。瀑布事件本身的 `Err` 仍可能来自其它订阅方，按「事件链失败」处理，错误正文不带入。

删除 `CompactHookError` 包装类型：它存在的唯一目的是在错误来源链里传递 `CompactError`，接管失败改为决策变体后不再需要；保留会让 `pub(crate)` 类型无人构造。

### D5 结果来源放在 `CompactionResult.origin`

C11 原计划给 `PreCompactDecision` 加字段。`PreCompactDecision` 的字面量构造点包含责任田外的 `hook-management/src/plugin/bridge.rs`（两处），新增字段会要求改该插件，违反「不改其它插件」的约束。

改为 `CompactionResult.origin: CompactResultOrigin { Engine, Prepared }`：

- `compact_prepare` 交付预备摘要时填 `Prepared`（`prepared_result()`）；
- `compact` 主流程采用 `pre/compact` 给出的结果时读它，判断「下游订阅方是否还有机会撤销」（预备摘要在事件链中途给出决策，链在其后结束，下游的 Abort / 改写不会运行）；
- 语义等价：区分位随结果走，比随决策走更贴近使用方（`post/compact` 替换结果时也保留来源）。

### D6 前缀 token 下限用计量服务的前缀切片计量

`ContextTokenMeterService::get_token` 本就按入参消息计量，传「锚点之前的前缀切片」即可。判定抽成纯函数 `prefix_gate(Result<u64, _>, minimum) -> PrefixGate`，三种结果：

- `Enough`：继续预生成；
- `BelowMinimum { tokens, minimum }`：记一条 debug（属性带实际值与下限）并跳过；
- `Unavailable`：与校验链 `TokensUnavailable` 同义，跳过；**不退化为「视为通过」**。

### D7 C7 不在引擎内实现（由 pre/compact 拦截天然满足）

设计的「租约命中跳过 pass 2」在本仓的落点是 `pre/compact`：`compact-prepare` 命中预备摘要时
直接给出 `PreCompactDecision.provided_result`，压缩主流程采用后**不再调用压缩引擎**
（`compact.rs` 的 `candidate()` 在 `provided_result` 分支直接返回）。因此：

- 交付侧没有任何「再生成一次摘要」的调用，也就没有 pass 2 可跳；
- 引擎跑起来时（主流程引擎路径、或 `compact-prepare` 后台 `generate_summary`），本来就该完整
  生成一次（pass 1 + 第 12 节轨迹）；后台生成若跳过 pass 2，预备摘要会缺第 12 节；
- 引擎契约 `CompactEngine::compact` 也没有租约入参，把租约端口挂在引擎上是错误分层：生产默认
  「永不命中」，真实链路里永远不可达。

所以本单元不引入 `PreparedLeaseSource`/`NoPreparedLease`，语义写进 `compact-prepare` 与
`compact-llm` 的模块文档。若将来设计改成「预备摘要在交付侧补生成第 12 节」，租约应经主流程
（它持有租约）传给引擎，而不是由引擎自行查询。

### D8 注释收口

`prepare.rs`（压缩完成后的过期预备请求抑制）与 `detect.rs`（请求来源守卫）的 TODO 改写为 `NOTE(...)`：说明当前为什么没有触发输入、将来条件变化时补在哪个函数。不改行为。

## Risks / Trade-offs

- **票据会把「生成期间有写入」从静默不一致变成失败**：这是 C1 的目的，但也会让手动 /compact 在摘要生成期间恰好有写入时失败。缓解：失败返回可诊断错误（`operation_id` + 种类），调用方可重试；普通引擎路径无票据，行为不变。
- **`CompactionResult` 加字段的所有构造点都要改**：共 4 处生产构造 + 1 处测试构造，全部在责任田内；外部仓无构造点。
- **前缀下限多一次计量调用**：只在轮次开始且已达预备档位时发生，一次同步计量。

## Migration Plan

1. 契约新增字段与变体（本仓自持契约，可直接加）。
2. 插件侧同步构造点与分支。
3. 单测 / 集成测试补齐后跑 fmt、clippy、workspace check、布局与边界门禁。
4. 回滚：契约与插件改动同属一个 commit，回退该 commit 即可恢复旧行为（无持久化数据格式变化）。

## Open Questions

无。请求来源资格、策略兼容守卫、媒体超限分支、压缩后关键内容恢复不在本单元，维持既有 NOTE 说明。
