# 记忆管理第三阶段四插件设计

## Context

依据设计文档：

- `详细设计-内核-上下文-记忆管理-记忆治理与生成.md`：3.1.6.1 事件订阅三要素与实现要点；3.1.6.3 的 `sr.memory-auto-workspace.*`（gate_decision、eligible_delta_filter、compact_hard_attempt、gate_skip_reconcile_and_guards、session_memory_notes、extract_on_turn_end、tool_projection_and_idle_timeout、failure_and_circuit_breaker）、`sr.memory-auto-experience.*`（cascade_extract、cascade_failure_isolation、three_step_extract）、`sr.memory-dream.*`（auto_dream_consolidation、consolidation_lock_contention、dream_report_activity）、`sr.memory-eliminate.*`（auto-eviction、enforce-before-extract）；3.1.6.4–3.1.6.10 的组件、数据模型、接口、可观测、DFX、配置与特性开关。
- `详细设计-内核-上下文-记忆管理.md`：3.1.6.3 的 `sr.memory-auto-workspace.session_start_inject`、`scan_directory`、`index_validate`、`entrypoint_truncate`、`inject_first_turn`、`memory_index_build`、`sr.memory-eliminate.auto_eviction_trigger`；3.1.6.4/3.1.6.5/3.1.6.6/3.1.6.10 的公开类型、接口、遥测与配置常量。
- `详细设计-内核-上下文-记忆管理-记忆类型.md`：dream Phase 5 经验精炼与规则 frontmatter 保留约束、共享事件语义。

基线为 `feat/memory-phase2` 的 `7461bc718`。工作只在 worktree `.agents/worktrees/memory-phase3`、分支 `feat/memory-phase3` 内完成。

### 横切约定

- 数值字面量带类型后缀（`5_usize`、`150_i32`、`600_000_i64`、`0.75_f64`）。
- 生产代码不使用 `.unwrap()`/`.expect()`/`panic!()`；错误统一映射 `MemoryError` 或 fail-soft 降级；锁中毒取回内部数据；测试允许 unwrap。
- 函数不超过 100 行、单文件除注释不超过 1000 行；路径/模式/字段分派优先表驱动。
- 日志仅记录流程、触发与错误；不输出提示词、消息正文、文件内容、用户查询或绝对路径；目录以 hash 或计数表示。
- 环境变量只经 `src/env_access.rs` 的 `declare!` + `Field::new` 声明后经 `ENVIRONMENT` 读取；配置走 `ConfigSchemaRegistry`/`SettingsProvider`；特性开关走 `FeatureFlagSdk`；启动方式读 `LaunchContextService`。
- Cordis 服务调用使用 `ServiceRef::call`/`call_async`；业务模块保持可同步测试的纯函数与状态机，异步边界在插件适配处。
- 测试全部放 `tests/`：`tests/unit/` 与源模块相对路径一致，集成测试 `tests/<snake_case>.rs`，插件生命周期 `tests/plugin.rs`，工厂归属 `tests/contract.rs`。
- 提交标题 `[Feature] ...` 等，遵循 `.gitmessage` 与 `commit-msg` 钩子；不创建 PR、不 squash。

### 知识路由

`routed_skills: ["test-driven-development"]`（加载并逐任务先写失败测试再实现；`rb-knowledge-routing` 在本环境未提供，按 rb-quick 等价流程执行）。

### 架构适配说明

1. **轮次结束事件点**：当前 `agent-runtime` 以 `LoopLifecycleWaterfall` 的 `AfterTurnEnd` 表达设计中的 agentloop stop hook / turn_end；三个轮次事件插件各自独立订阅该 waterfall，互不调用，`agentId` 非空判断通过 `payload.agent_context.agent_kind.is_some() || parent_agent_id.is_some()` 完成。compact 触发通过 `CompactPreCompactEvent`（before 压缩硬触发）与 `CompactCompletedEvent`（压缩后游标校准/会话记忆截断）接入。
2. **会话消息来源**：`LoopLifecycleHook.payload.turn.messages` 为 `KernelMessage`；插件在存在 `SessionService` 时经 `get_session_messages` 取带 UUID 的会话视图（支持 covered-range/游标），缺席时由 turn 消息合成稳定序列消息。两类来源统一转换为契约 `MemoryTranscriptMessage`。
3. **子代理 fork 能力**：当前 `SubagentService` 支持 `RunMode::SilentFork`（继承上下文、内存记录、`wait_subagents`/`terminate`）与 `RunMode::Sync`（自包含任务提示、结构化 `SyncResult`）、`maxTurns`（`DispatchInput.max_turns`）、工具白名单（`DispatchInput.tool_policy.allow`）、`cwd`、`system_prompt`。本阶段提供可注入 fork 端口：生产适配优先 `SilentFork` + 120s `wait_subagents` 超时，父会话非交互或 fork 不可用时降级 `Sync` + `tokio::time::timeout(120s)`；均受 `max_turns=5` 与 `EXTRACTOR_ALLOWED_TOOL_NAMES` 白名单约束。当前契约缺少 `skipTranscript`/`clearSessionContext` 独立开关、工具 schema `ToolSearch` `defer_loading` 字段与 `refreshTools` 回调、运行时 `canUseTool` 权限回调（仅能通过 `ToolPolicy` allow/deny 表达）；按 TODO 纪律记录外部 TODO，并提供纯函数投影/路径校验与输出目录过滤 workaround。
4. **配置读取**：设计“settings.json 每次决策/淘汰/调度时读取”。Cordis 配置读取为异步，同步业务入口使用最近一次解析快照；插件在 `apply`、`AfterTurnEnd`、`SessionStart`、`CompactCompleted`、自动淘汰/提取/调度入口读取 `SettingsProvider`（用户层 `read_user`，失败回退默认值），更新服务快照后调用同步业务逻辑。`autoMemoryGate`/`autoMemoryEviction`/`autoDreamEnabled`/`autoMemoryEnabled`/`experienceEnabled`/`memoryExtractEnabled`/`memoryExtractInterval` 通过 `ConfigSchemaRegistry` 注册。
5. **可观测与 SSE**：当前仓无源码 observability `writeStructuredEvent` 端口；遥测事件以 `tracing` 结构化日志（固定 target、固定事件名、低基数字段）等价承载；`dream.*` SSE 事件通过本地 Cordis 事件 + 可选 `PublicEventMappingService` 映射接入现有公共事件链路，载荷字段对齐 `core_wire::events::dream`（`sessionID`/`operationId`/…），发布失败只 warn。`memory-management/memory.write`/`memory-management/memory.delete` 继续走现有 Cordis 总线事件。
6. **进程启动 dream 调度**：当前仓 `SchedulerService` 是 Turn 调度器，不是通用定时后台服务；按设计原文“进程启动调度入口待定时后台服务另行设计”，记录外部 TODO，不新增伪调度器；turn_end 触发调度完整实现。
7. **环境变量**：`CODEAGENT3_MEMORY_FORK_IDLE_TIMEOUT_MS`、`CODEAGENT3_DISABLE_AUTO_MEMORY`、`CODEAGENT3_SIMPLE`、`CODEAGENT3_REMOTE`、`CODEAGENT3_REMOTE_MEMORY_DIR`、`CODEAGENT3_MEMORY_DIR_OVERRIDE` 在各插件 `env_access.rs` 精确声明；读取失败/未设置回落默认值。

## 决策

### D1 契约扩展（context-management-contracts::memory）

- 各治理插件目录的 `types.rs` 新增：
  - 淘汰：`EvictionConfig`（默认 max_age_days=15、min_recall_count=3、protection_days=3、max_files=150）、`EvictionResult`、`EnforceLimitResult { evicted_count, tiers_used }`、`EvictDecision`、`EvictionStats`（scanned/candidate/evicted/failed/protected/high_recall/young 计数）。
  - 自动记忆门控：`GateDecision`（Skip/Enqueue/HardAttempt）、`GateReason`（15 项）、`GateSignalValues`、`GateInput`、`GateResult`、`TriggerSource`、`GateConfigParams`（11 子项 + 计算出的 normal/high 阈值 + memory_extract_interval；`compute_thresholds` 按 `min(threshold×ratio, cap)`，缺省 threshold=150000 得 20000/40000）、`GateSignalsResult`、`CoveredRange`、`ExtractOptions`、`ExtractProduct`、`CircuitBreakerState`、`MemoryTranscriptMessage`/`MemoryToolCall`/`MessageRole`、`SessionMemoryTemplate`、`TruncationResult`。
  - 经验提取：`ExperienceExtractionState`、`PendingContext`、`ExperienceProduct`、`ExperienceFrontmatter`。
  - 梦境：`DreamActivity`、`DreamTaskState`、`DreamTaskStatus`、`DreamPhase`、`DreamTurn`、`DreamScheduleConfig`、`DreamGateDecision`/`DreamGateReason`。
- `common/constants.rs` 定义 `REFINE_INSTRUCTIONS`（与 phase2 常量文本一致）及默认阈值常量；`memory_management::memory_experience` 的 `constants` 子模块改为 `pub use context_management_contracts::memory::REFINE_INSTRUCTIONS`，实现 dream 编译期引用且无运行时调用边。
- `common/events.rs` 不改变既有事件；各治理插件目录的 `api.rs` 与 `service.rs` 新增 trait 与服务槽：
  - `MemoryEliminateService` `codeagent.memory.eliminate`（`MemoryEliminateApi`：`enforce_memory_limit`、`evict_memories`、`trigger_auto_eviction`、`observe_directory`、`eviction_config`/`update_eviction_config`）。
  - `MemoryAutoWorkspaceService` `codeagent.memory.auto_workspace`（`MemoryAutoWorkspaceApi`：`evaluate_gate`、`construct_eligible_delta`、`compute_gate_signals`、`reconcile_memory_cursor`、`record_covered_range`、`session_start_inject`、`load_session_memory_prompt`、`build_session_memory_update_prompt`、`is_session_memory_empty`、`truncate_session_memory_for_compact`、`drain_pending_extraction` 由插件适配暴露）。
  - `MemoryAutoExperienceService` `codeagent.memory.auto_experience`（`MemoryAutoExperienceApi`：`build_extract_prompt`、`extract_written_paths`、`state_snapshot`、`drain_pending_experience_extraction` 由插件适配）。
  - `MemoryDreamService` `codeagent.memory.dream`（`MemoryDreamApi`：`is_gate_open`、`schedule_decision`、`build_consolidation_prompt`、`collect_dream_activity`、`generate_report`、`write_report`、`try_acquire_consolidation_lock`、`rollback_consolidation_lock`、`read_last_consolidated_at`）。
- 所有跨插件方法返回 `Result<T, MemoryError>` 或纯值；`MemoryError` 不新增破坏性变体。

### D2 memory-eliminate

- `EvictionConfig` 从 `SettingsProvider` 的 `autoMemoryEviction` 读取并校验范围（maxAgeDays>0、minRecallCount≥0、protectionDays>0、maxFiles>0），非法值回退默认。
- 目录计数：递归 `.md` 文件，排除 `MEMORY.md`、隐藏文件/目录、`.archive` 路径；`observe_directory` 单遍计数 (`O(n)`)，目录不可读返回 `Err(DirUnavailable)` 且调用方静默跳过；`memory.dir_counts` 结构化日志带 dir hash/file_count/memory_type。
- 阈值自查：`check_and_trigger_auto_eviction` 当 `count > maxFiles` 时由插件 `tokio::spawn` 后台执行 `evict_memories`（fire-and-forget，不阻塞）；插件在 `SessionStartEvent` 解析会话 cwd 的默认 auto memory 目录触发自查，公开 `observe_directory` 供目录访问时机调用（auto-workspace 在 memory section 渲染后异步触发）。`memory-auto-workspace` 也在提取前调用 `enforce_memory_limit`。
- 分层淘汰纯函数 `classify_candidates(files, stats, now_ms, config, tier)`：
  - Tier 1：`age_days > max_age_days && recall_count < min_recall_count`；
  - Tier 2：放宽为 `age_days > max(1, max_age_days/2)` 且 `recall_count < max(0, min_recall_count-1)`；
  - Tier 3：年龄超过 `protection_days` 的文件按 `last_accessed_at_ms` 升序排列选最旧；
  - 所有层都不淘汰处于保护窗口内（`age_days <= protection_days`）的文件；统计缺失时 recall=0、lastAccessed=mtime；按候选顺序逐文件 unlink，失败记 errors/warn 继续；淘汰总量只到 `count <= maxFiles` 为止。
- 事件与遥测：每次成功 unlink 后经事件发射器发 `memory-management/memory.delete{memory_dir, filename, reason}`（reason=`auto_eviction`/`enforce_limit`）；操作同链 operation_id（UUID v4）；结构化日志 `memory.eviction.triggered/started/completed/skipped/failed`、`memory.enforce_limit.started/completed` 字段按设计（不含路径明文，使用 dir hash）。
- `enforce_memory_limit(memory_dir, signal)`：同步扫描实际文件数（不做 150 截断）→ ≤maxFiles 或目录不可读直接返回 `{0, []}` 无事件；否则 `memory.enforce_limit.started`，按 Tier 1→2→3 层间重扫，达标或层耗尽或 signal cancel 即停；`tiers_used` 记录实际发生淘汰的层号；`remaining_count=-1` 用于扫描失败；取消安全保留已删变更；逐文件 unlink 失败不返回 Err；统计不可用按空映射。完成后发 `memory.enforce_limit.completed` 并返回 `EnforceLimitResult`。
- 插件服务发布 `MemoryEliminateService`，可选依赖 `FileSystemService`、`MemoryStatsService`、`SettingsProvider`、`ConfigSchemaRegistry`、`SessionService`；退役清除登记。

### D3 memory-auto-workspace

- 门控（纯函数 `evaluate_gate(GateInput) -> GateResult`）严格固定顺序：
  1. `!gate_enabled` → Skip(GateDisabled)；
  2. eligible delta 为空 → Skip(NoEligibleDelta)；
  3. `adaptive_gate_enabled=false`：`turns_since_last_extraction >= memory_extract_interval` → Enqueue(FixedRound)，否则 Skip(BelowFixedRound)；compact 同样走固定 N 轮；
  4. 普通轮次且 `ordinary_turn_extraction_enabled=false` → Skip(OrdinaryDisabled)；
  5. `breaker_active` → Skip(CircuitBreaker)；`!cooldown_elapsed` → Skip(Cooldown)；
  6. `trigger_source=Compact` → HardAttempt(CompactTrigger)；
  7. `delta_tokens >= high_delta_tokens` → Enqueue(HighDelta)；
  8. `delta_tokens >= normal_delta_tokens` 时按 `durable_signal > task_boundary > context_pressure_high > tool_calls_enough` 顺序返回 Enqueue(DurableSignal/TaskBoundary/ContextPressure/ToolCallsEnough)，无信号 Skip(BelowThreshold)；低于中门槛 Skip(BelowThreshold)；
  9. 配置非法（ratio/cap/interval 越界）→ Skip(InternalError)。
  信号计算：`compute_gate_signals` 用 10 条 `LazyLock<Regex>`（9 组语义类：显式记住中/英、稳定偏好中/英、禁止类、项目规则、命令事实、环境事实、调试结论），task boundary 模式、工具调用计数阈值、上下文压力比例；delta token 估算 `chars/4`。`GateResult.signals` 填充 `GateSignalValues`。
- 增量过滤（纯函数 `construct_eligible_delta`）：先按数组索引过滤 `CoveredRange`（start/end 均命中则排除区间；仅一端命中只排除该端点；记录按 start/end 对追加不合并），再仅保留 user/assistant（剔除 system/tool/attachment/extension/compact_boundary/revert_boundary runtime wrapper），最后剔除 `memory_saved` 系统消息；记录顺序保持原序。
- 游标与覆盖：per-session `CoveredRange`（cursor_uuid + ranges）；仅提取成功后推进 cursor 并 `record_covered_range`；compact 触发不推进；`reconcile_memory_cursor(new_anchor, remaining_ids)` 锚点存在时设 cursor 到该 UUID 并 `cleanup_before_cursor` 清理过期 ranges，锚点不存在时完全重置；`has_memory_writes_since` 扫描 delta 中 Write/Edit 工具调用目标位于 memory_dir（路径归一化前缀）判断主 agent 已写，命中时跳过 fork、推进游标并记录 covered range。
- 门控入口守卫链（插件/协调器）：`agent_id` 非空/子代理早返回；`memoryExtractEnabled=false` 早返回；`isAutoMemoryEnabled()=false`（环境变量链优先）早返回；远程模式（`CODEAGENT3_REMOTE` 且无 `CODEAGENT3_REMOTE_MEMORY_DIR`）早返回；`inProgress` 早返回且不暂存不计数。
- 提取主流程（`ExtractMemoriesCoordinator`，每会话状态）：门控通过 → 若互斥命中则推进游标并结束 → 调用 `MemoryEliminateService::enforce_memory_limit`（缺席/失败 fail-soft 继续）→ 本地扫描目录清单（2000ms 预算、排除规则、mtime 降序、150 条、MemoryStatsService 补 recallCount；超时跳过本轮且游标不推进）→ 构造提取提示词（含 eligible delta、目录清单、两步保存 `.md` + `MEMORY.md` 指针行、只写 memory_dir）→ fork 端口（`maxTurns=5`、idle timeout 120s、工具白名单投影、`createAutoMemCanUseTool` 语义约束）→ 成功后扫描新增/变更文件作为 writtenPaths（过滤 MEMORY.md 与越界路径）→ 写入 `memory_saved` 系统消息（仅主题文件，排除 MEMORY.md；可选 SessionService append）→ 本地 `validate_memory_index`（清理悬空指针）→ 对每个 writtenPath 发 `memory-management/memory.write{memory_dir, filename, memory_type}` → 推进游标/covered range（compact 触发除外）→ 熔断计数归零、冷却基准更新。失败：failures+1，cursor 不动，仅 warn；连续 3 次非 abort 失败置 breakerTrippedAt，冷却 10 分钟内 Gate 返回 CircuitBreaker，冷却后允许 1 次重试（清 breakerTrippedAt 不重置 failures），成功归零，再失败重新熔断；abort 不计入失败；Gate skip 不重置冷却计时。
- 工具投影：常量 `EXTRACTOR_ALLOWED_TOOL_NAMES = ["Read","Grep","Glob","Bash","Edit","Write","ToolSearch"]`；`project_tool_schemas` 白名单过滤（非黑名单），`ToolSearch` 保留并标注 defer_loading（纯模型/JSON schema 投影），`refresh_tools` 回调保持过滤结果不泄漏全量工具；`can_use_tool` 采用 memory-workspace 同语义（Read/Grep/Glob 放行、Bash 只读且 Windows 拒 head/tail、Edit/Write 仅 memory_dir 内）。
- `session.closed`：插件订阅 `SessionClosedEvent`，调用 `drain_pending_extraction(session_id, 60s)` 等待该会话在途提取完成或超时，随后移除会话状态；多会话状态以 `HashMap<SessionId, SessionState>` 隔离，临界区不带 await。
- session memory 第二通道（`SessionMemoryPrompt`）：`load_session_memory_prompt(home_dir)` 优先读 `~/.cac/session-memory/config/template.md`、`prompt.md`，ENOENT 或读取失败均回退内置 10 章节模板（Session Title/Current State/Task specification/Files and Functions/Workflow/Errors & Corrections/Codebase and System Documentation/Learnings/Key results/Worklog + 斜体说明行）；`build_session_memory_update_prompt(current_notes, notes_path)` 单次遍历替换 `{{currentNotes}}`/`{{notesPath}}` 并执行 `analyze_section_sizes`：逐章节 token 估算 >2000 列出超限章节，总 token >12000 追加 CRITICAL 强制压缩指令（优先保 Current State 与 Errors & Corrections）；`is_session_memory_empty` 裁剪后与内置模板一致判断；`truncate_session_memory_for_compact` 逐章节 ≤8000 字符行边界截断并附 `[... section truncated for length ...]`；`read_session_notes`/`write_session_notes`/`setup_session_memory_file` 读写会话笔记文件；`SESSION_MEMORY_GATE_ENABLED=false` 硬编码（休眠），纯阈值判定 `should_extract_session_memory` 按初始化 10000 token / 更新增长 5000 且工具调用 ≥3 或 token 达标且末轮无工具调用实现，AfterTurnEnd 调用入口在休眠时直接返回；CompactCompleted 时若笔记存在且非空执行截断写回并触发 `memory-management/memory.write` 语义（memory_type=`session-memory`）。
- 首轮注入/prompt section：插件在 `ContextPromptService` 可选在场时注册 `"memory"` section（priority 100，易失段 `cache_break=true`），渲染回调按 session cwd 解析 memory_dir，执行 `session_start_inject`：`ensure_memory_dir_exists`（递归幂等，失败 warn 不抛）→ `validate_memory_index`（悬空清理，ENOENT 静默）→ `build_memory_lines` + `build_memory_prompt` 读取 `MEMORY.md`、200 行/25000 字节双层截断、空入口提示；不触碰 FTS5；开关链：`CODEAGENT3_DISABLE_AUTO_MEMORY`→`CODEAGENT3_SIMPLE`→`CODEAGENT3_REMOTE` 且无 `CODEAGENT3_REMOTE_MEMORY_DIR`→settings `autoMemoryEnabled`→默认 true。disable 时返回 None 且无磁盘副作用。插件 defer 注销 section。
- 插件事件订阅：`LoopLifecycleWaterfall` AfterTurnEnd（独立触发门控+提取；agent_id/子代理早返回）、`CompactPreCompactEvent` around（adaptive+delta 非空+compactHardAttemptEnabled 时 hard_attempt；compactBarrierTimeoutMs>0 时 barrier 等待；不检查 `compactHardAttemptEnabled` 于 gate 内部而由本插件调用方守卫）、`CompactCompletedEvent` observer（reconcileMemoryCursor 到压缩后最新消息锚点、清理 covered range、会话笔记截断）、`SessionClosedEvent`。参数从 SettingsProvider 每次相关入口读取并更新配置快照。

### D4 memory-auto-experience

- 门控：`isAutoMemoryEnabled`（同一环境变量链+settings）与 `isExperienceEnabled`（autoMemoryEnabled=false 时联动 false；settings `experienceEnabled` 默认 true）。入口独立订阅 `LoopLifecycleWaterfall` AfterTurnEnd，与 auto-workspace 无调用边；任何异常仅 warn 并发结构化 `cac_experience_extract_error`，不写入对方熔断计数。
- per-session 状态机：`ExperienceExtractionState { in_progress, pending_context, trailing_run_count }`；同一会话运行中再次触发时将最新上下文 coalescing 覆盖进 `pending_context`；当前完成后若存在 pending 且 `trailing_run_count < MAX_TRAILING_RUNS(2)` 则继续运行并递增，达到上限丢弃 pending 并 warn；会话间 HashMap 隔离。
- 轨迹采集：优先经可选 `SessionService::get_session_messages` 取消息视图，其次读取可选 `TranscriptService::get_transcript_path` 的 jsonl 轨迹文件并解析消息条目，退回 turn 消息；转换为 `MemoryTranscriptMessage` 摘要文本。历史素材读取 `MemoryExperienceService::read_experience_index`（经契约可选，缺席时本地读 `_experienceIndex.json` 或空）用于防重复。
- 三步提示词 `build_experience_extract_prompt` 包含：Step1 触发判定（强触发 9 项任一 / 弱触发 9 项 ≥2 默认收集，无强触发且弱触发不足 3 项停止不写）；Step2 证据锚定前置检查 + 7 段模板（场景/关键信号/本质/做法/下次更快/适用边界/证据或例子）+ 四步泛化 + 6 维质量评分（复用表达 20/可执行性 20/证据充分性 15/边界清晰度 15/可检索性 15/信噪比 15，<50 放弃）+ Tier 映射 S/A/B/C/D + 7 类 category；Step3 写 `experience_<category>_<slug>.md`（单会话上限 `MAX_EXPERIENCES_PER_SESSION=1`）并追加 `MEMORY.md` 指针行。
- fork 执行：可注入 `ExperienceExecutor`；生产调用子代理（`max_turns=5`、工具白名单含 Read/Grep/Glob/Edit/Write、idle timeout 120s、cwd=directory、严格提示只写 experience 与 MEMORY.md）；前后文件快照发现写入路径（过滤非 memory_dir/非 experience_ 或 MEMORY.md），同时接受 executor 返回路径；写入路径为空时不重建索引、不写事件。
- 成功后：对每个写入路径发 `memory-management/memory.write{memory_dir, filename, memory_type:"experience"}`；经可选 `MemoryExperienceService` 重建索引（`rebuild_index` + `rebuild_experience_index`，失败 warn）或注入 `ExperienceIndexMaintainer`；本地 `validate_memory_index` 清理 MEMORY.md 悬空指针；可选 SessionService 追加 `experience_saved` 系统消息（subtype=`experience_saved`，文本含路径清单）；结构化 `cac_experience_extract_complete`（session_id hash、written_count）与 `cac_experience_extract_error`。
- `session.closed`：等待该会话在途与 pending 提取（60s 超时兜底）后清理状态。
- 索引重建失败、fork 失败、无产出均仅 warn 与打点，不影响主流程与 auto-workspace。

### D5 memory-dream

- 配置与门控：settings `autoDreamEnabled` 默认 false，`autoMemoryEnabled`/环境链同上，`CODEAGENT3_REMOTE` 真值为远程模式；总门控 `is_gate_open = !remote && autoMemoryEnabled && autoDreamEnabled` 任一不满足短路返回 Skip(Disabled)；调用方守卫（turn_end）：`agent_id` 非空/子代理不触发、`LaunchContextService` 非交互（scripted -p/bare/headless）不触发。会话门控扫描节流 10 分钟（内存记录上次扫描时间）。
- `DreamScheduleConfig { min_hours: 24, min_sessions: 5 }`；cheapest-first：
  1. `read_last_consolidated_at` 仅一次 stat `.consolidate-lock` 的 mtime（缺省 0）→ `hours_since = (now - last)/3600`，未达 min_hours → Skip(NotEnoughHours)；
  2. `list_sessions_touched_since(since_ms)` 扫描会话数据/转录文件 mtime > last 计数（去重 session_id；扫描失败按 0 不抛）→ 未达 min_sessions → Skip(NotEnoughSessions)；
  3. `try_acquire_consolidation_lock`：读锁文件 mtime+body PID；若 mtime 距今 < HOLDER_STALE_MS(3600000) 且 PID 存活（可注入 `ProcessProbe`；默认 Unix `/proc/<pid>`、Windows `tasklist` 探测）→ 返回 None（`LockHeld`）；否则原子写入本进程 PID（临时文件+rename）并回读校验等于本 PID（后写者胜，竞争失败返回 None）；返回 priorMtime（原锁 mtime ms，原不存在为 0）。锁文件路径 `<memory_dir>/.consolidate-lock`。
- 锁回退 `rollback_consolidation_lock(memory_dir, prior_mtime_ms)`：清空 PID 体 + 以 `File::set_modified` 回退 mtime；prior_mtime=0 删除锁文件；失败仅 warn。
- 整理提示词 `build_consolidation_prompt(memory_dir, context)`：包含 5 阶段 Orient → Gather（每日日志/漂移记忆/转录窄检索 grep+tail -50，禁止整读 JSONL）→ Consolidate（合并到既有主题文件避免近重复；相对日期转绝对日期；删除被推翻旧事实；保留 frontmatter type/layer）→ Prune（MEMORY.md ≤200 行 ≤25KB、条目单行约 150 字符、超约 200 字符移入主题文件）→ Experience Refinement（读取 `_experienceIndex.json` 选精炼子集，无经验文件跳过，精炼后重建索引）；嵌入契约共享常量 `REFINE_INSTRUCTIONS`（编译期引用，无运行时 memory-experience 插件调用）；明确不硬删、归档到 `.archived/<category>/`、SKILL 内容不可变、反编造约束。
- 后台任务：AfterTurnEnd 调度通过后生成 `operation_id`（UUID v4）、`tokio::spawn` 任务并登记 `DreamTaskRegistry`（按 operation_id 保存状态/句柄，任务结束注销，MAX_TURNS=30 最近轮次窗口），不阻塞 turn end；失败/中止时 rollback 锁；任务超时 5 分钟 abort 走失败路径；插件 defer 取消/等待在途任务，未完成任务随运行时关闭，锁由 1h mtime 过期兜底。发出本地公开事件（对齐 core-wire dream 属性）：`dream.started`、`dream.progress`、`dream.completed`、`dream.failed`、`dream.aborted`（error 经 `redact_secrets`：api_key/token/sk-/bearer 赋值与 URL query 脱敏），经可选 `PublicEventMappingService` 注册映射；同步输出 `auto_dream.*` 结构化遥测（gate.skipped level debug、started/completed/failed/aborted/killed、lock.acquire.failed）。
- 整理活动：执行前后读取 `_experienceIndex.json`（本地解析，损坏按空）；`collect_dream_activity(since_ms, before, after, memory_dir, stats)`：新增文件名→extracted；同文件名 updated_at 变化→refined；消失→archived；扫描 `.archived/<category>/*.md` 递归解析归档注释（Archived/Superseded by/Replaced by/→）提取目标文件名，若目标在新增集合则 merged+1 否则纯归档 archived+1；`memory-stats` 经 `MemoryStatsService::read_memory_stats` 取反馈窗口（lastPositive/NegativeFeedbackAtMs > since_ms）与低质量（low_quality_recall_count ≥3）；填充 `DreamActivity` 全字段。`generate_report` 纯字符串拼接 Overview / Extraction / Refinement / Feedback / Quality Observations / Follow-up Items（负反馈 >0 或低质量 >0 或提取 >5 时列复查/归档建议；无活动用兜底文案；无质量问题 Follow-up 输出 `No quality issues detected`）；`write_report(memory_dir, date, report)` 写 `dream-reports/YYYY-MM-DD.md`，同日追加不覆盖（带分隔标题）。
- 整理后同步：本地重建 `_experienceIndex.json` 与 `lexical-v1.json`（扫描 `experience_*.md`，严格/兼容解析 frontmatter 构建 `ExperienceIndexEntry` 保留低质量计数/正面标记，计算 df/avgFieldLength/totalEntries；写入失败 warn）→ 本地 `validate_memory_index` 清理悬空指针 → 对整理涉及文件发 `memory-management/memory.write{memory_dir, filename, memory_type}` → 可选 `MemoryStatsService::cleanup_orphaned_stats`/`merge_archived_stats`（stats 缺席 fail-soft）。

### D6 装配与外部 TODO

- `contracts/core-plugins.json` 保持单一 `memory_management` 条目（directory `crates/core/plugins/context-management/memory-management`，package `codeagent-plugin-memory-management`，domain context-management，delivery mvp），不登记四个/13 个 plugin_id；运行 `python -B scripts/generate_core_plugin_catalog.py`。
- Cargo workspace 不新增 crate，维持单一 `memory-management` member；bootstrap-runtime 从 `codeagent_plugin_memory_management` 引入四个组件，在 phase2 migration 之后按 `memory-eliminate → memory-auto-workspace → memory-auto-experience → memory-dream` 挂载；退役顺序逆序放于 phase2 记忆服务之前。bootstrap-plan 在 MemoryStatsService/MemoryWorkspaceService 之后声明四个服务及其真实依赖/可选依赖，保证合法拓扑序且无晚发布重启。
- 外部阻塞 TODO（逐条写入 openspec design 与源码注释，写明原因/AR/降级/解除条件）：
  1. `TODO(memory-external: SubagentService 缺少 fork 的 skipTranscript/clearSessionContext 参数、工具 schema defer_loading 字段与 refreshTools 回调、运行时 canUseTool 权限回调)`：AR-WS-T01..T04 / AR-EXP-T02 / AR-DREAM-D02；当前以 `SilentFork` 优先、`Sync` 降级、`max_turns=5`、`ToolPolicy` 白名单、提示词约束与输出路径过滤 workaround，工具 schema 投影为纯函数；解除需 subagent/agent-runtime 契约扩展并暴露回调。
  2. `TODO(memory-external: 进程启动 dream 调度入口待定时后台服务另行设计)`：设计 3.1.6.1/3.1.6.4 明确“进程启动调度入口待定时后台服务另行设计”；当前只实现 turn_end 触发调度；解除需宿主定时调度服务提供秒/小时级后台任务端口。
  3. `TODO(memory-external: 结构化 observability writeStructuredEvent 端口缺失)`：设计 3.1.6.7 遥测事件经 observability 插件统一发射；当前仓只有工具/存储遥测槽与 tracing，当前以 tracing 固定事件名/字段等价承载；解除需 observability 契约提供通用结构化事件端口。
  4. `TODO(memory-external: 无通用 session post-sampling hook 专用事件)`：设计 session-memory 由 post-sampling hook 触发；当前仓以 `LoopLifecycleWaterfall` AfterTurnEnd 等价接入且特性硬编码休眠；解除需宿主提供 post-sampling 事件点（若未来启用休眠特性）。

## 文件结构

| 文件/目录 | 作用 | 依据 |
|---|---|---|
| `crates/core/contracts/context-management-contracts/src/memory/{memory_eliminate,memory_auto_workspace,memory_auto_experience,memory_dream,common}/` | 四组件类型、常量、服务槽 | 治理稿 3.1.6.5/3.1.6.6 |
| `crates/core/plugins/context-management/memory-management/src/memory_eliminate/` | 计数自查、三级淘汰、`enforce_memory_limit`、事件与遥测 | 治理稿 auto-eviction/enforce-before-extract；主稿 auto_eviction_trigger |
| `crates/core/plugins/context-management/memory-management/src/memory_auto_workspace/` | 门控、信号、增量过滤、覆盖范围、熔断、工具投影、fork 提取、session memory、prompt section | 治理稿 auto-workspace 全部 SR；主稿 session_start_inject/scan/validate/truncate/inject_first_turn/memory_index_build |
| `crates/core/plugins/context-management/memory-management/src/memory_auto_experience/` | 独立 turn end 触发、coalescing 状态机、三步提示词、fork 提取、索引维护、排空 | 治理稿 auto-experience 全部 SR |
| `crates/core/plugins/context-management/memory-management/src/memory_dream/` | 调度门控、整理锁、5 阶段提示词、DreamTask、活动报告、整理后同步、SSE | 治理稿 dream 全部 SR |
| `crates/core/plugins/context-management/memory-management/src/memory_experience/constants.rs` | 重新导出契约共享 `REFINE_INSTRUCTIONS` | AR-EXP / dream 编译期复用 |
| `contracts/core-plugins.json`、`core-plugin-catalog` | 插件清单与生成目录 | 门禁 |
| `crates/core/bootstrap-plan/src/default_plan.rs`、`crates/core/bootstrap-runtime/src/service/runtime_plugins.rs` | 装配顺序与退役 | 启动无重启门禁 |
| `docs/plugin-boundaries.md` | 插件表与边界说明 | 文档清单 |

## Test Design

| 用例 | 期望值（字面量锁定） | 来源 |
|---|---|---|
| 服务槽名 | `codeagent.memory.eliminate` / `codeagent.memory.auto_workspace` / `codeagent.memory.auto_experience` / `codeagent.memory.dream` | 3.1.6.6 |
| 淘汰配置默认 | max_age_days=15、min_recall_count=3、protection_days=3、max_files=150；非法 settings 回退默认 | AR-ELIM-E01 / 3.1.6.10 |
| 分层淘汰 | Tier1 age>15 且 recall<3；Tier2 age>7 且 recall<2（max_age/2 下限 1、recall-1 下限 0）；Tier3 保护窗口 3d 外按 lastAccessedAtMs 最旧；窗口内永不淘汰 | AR-ELIM-E01 |
| 计数自查 | 160>150 触发后台淘汰；≤150 不触发；目录不可读无事件无错误传播；淘汰后发 `memory-management/memory.delete{memory_dir,filename,reason}` | AR-MEM-AE01–04 |
| enforce_memory_limit | 未超限/不可读返回 `{0,[]}` 无事件；超限同步按层重扫降至 ≤maxFiles；取消当层停止；unlink 失败继续；失败扫描 remaining_count=-1 | AR-ELIM-EN01/02 |
| 门控六步 | 15 项 reason 逐项命中；compact 在 adaptive=true 且 delta 非空过冷却后直接 HardAttempt(CompactTrigger)；adaptive=false 走 FixedRound/BelowFixedRound；信号优先级 durable>task_boundary>context_pressure>tool_calls | AR-AUTO-G01/G02/G04 |
| 持久信号 | 10 条正则覆盖 9 组语义类；中英显式记住/偏好、禁止、项目规则、命令、环境、调试结论命中 durable | 3.1.6.2/3.1.6.3 |
| 增量过滤 | 三类固定顺序；covered range 两端命中排除区间、单端只排除端点；non user/assistant 与 memory_saved 剔除；记录独立追加不合并 | AR-AUTO-E01–03 |
| 游标与互斥 | 成功推进、失败不动、compact 不推进；reconcile 锚点存在设游标并清过期 range、不存在重置；主 agent Write/Edit 记忆目录命中互斥跳过 fork 并推进游标 | AR-AUTO-G03/H01–H03/WS-E02 |
| 熔断冷却 | 连续 3 次非 abort 失败熔断；10 分钟冷却期望 `GateDecision::Skip + CircuitBreaker`；冷却后清 breakerTrippedAt 允许 1 次；成功 failures=0；再失败重新熔断；abort 不计数；Gate skip 不重置冷却基准 | AR-WS-F01–F03 |
| 工具投影/idle | 白名单保留 Read/Grep/Glob/Bash/Edit/Write/ToolSearch 并去其他；ToolSearch 保留 defer_loading；refresh 后仍过滤；headless 120s 无产出超时错误计入失败；Bash 越权/记忆目录外 Edit 拒绝 | AR-WS-T01–T04 |
| 提取主流程 | enforce_limit → 扫描超时(2000ms)跳过且游标不动 → fork(maxTurns=5) → memory_saved 仅主题文件 → validate → `memory-management/memory.write{memory_dir,filename,memory_type}` → 推进游标；compact 触发不推进 | AR-WS-E01–E03 |
| session start inject | 开关关闭返回 None 无磁盘副作用；开启建目录幂等、清悬空指针、返回含 `## MEMORY.md` 文本；不触碰索引；目录失败 warn 不抛；注册/注销 `memory` section | AR-MEM-S01–S05/AR-AWS-MI01–03 |
| 扫描与截断 | 排除 MEMORY.md/隐藏/.archive/非 md；mtime 降序 150 截断；200 行/25000 字节先按行再按换行截断并 WARNING；空入口提示 currently empty | AR-MEM-SC01–05/ET01–04/AWS-MI02–03 |
| 会话记忆 | 自定义模板优先，缺失/读取失败回退内置 10 章节；isSessionMemoryEmpty 判空；update prompt 单次替换与 >12000 CRITICAL/单节 >2000 清单；compact 每节 8000 字符截断附注；sleeping gate 返回跳过；compact completed 截断写回 | AR-AWS-I02–I05/AR-AUTO-SM01–04 |
| 经验提取 | 门控/状态机 inProgress 暂存覆盖 pending、trailingRunCount≥2 丢弃；成功写路径非空重建索引+validate+`memory-management/memory.write`+experience_saved；失败仅 warn/打点不影响记忆提取；session.closed 排空 60s | AR-EXP-C01–C03/F01–F02/T01–T03 |
| dream 门控 | autoDreamEnabled=false/远程/autoMemory 关闭短路 Disabled；子代理/非交互跳过；时间 <24h NotEnoughHours；会话 <5 NotEnoughSessions；cheapest-first 顺序 | AR-DREAM-D01 |
| 整理锁 | mtime<1h 且 PID 存活返回 None；mtime≥1h 即使 PID 存活可回收；并发写入后写者胜；回退清 PID 体+utimes，prior=0 删文件；失败仅告警 | AR-DREAM-L01–L03 |
| 整理提示词 | 含 Orient/Gather/Consolidate/Prune/Experience Refinement 五阶段、`REFINE_INSTRUCTIONS` 全文、不硬删/归档/保留 type layer/禁止整读 JSONL/反编造/SKILL 不可变 | AR-DREAM-D02 |
| 活动报告 | 前后索引对比新增/精炼/消失；归档注释指向新增判 merged 否则 archived；stats 反馈窗口与低质量≥3；Follow-up 条件；纯字符串拼接、同日追加不覆盖 | AR-DREAM-R01–R03 |
| 插件生命周期 | 四插件 descriptor/factory 归属、服务发布与 dispose 退役、可选依赖缺失仍可激活、事件订阅清理 | developer-guide 3.2 |

## 验证

`cargo fmt --all -- --check`、单一 crate 四个新子模块与契约/phase1-2 回归 `cargo test`、`cargo check --workspace --all-targets --locked`、受影响目标 `cargo clippy --all-targets --no-deps -- -D warnings`、`python -B scripts/check_plugin_boundaries.py`、`python -B scripts/check_test_layout.py`、`python -B scripts/generate_core_plugin_catalog.py --check`、`openspec validate memory-phase3-quick --strict`、rb-verify 等价流水线。
