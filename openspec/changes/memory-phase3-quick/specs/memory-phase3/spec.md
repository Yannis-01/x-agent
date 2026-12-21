## ADDED Requirements

### Requirement: 记忆域第三阶段四插件契约与服务槽

`context-management-contracts::memory` SHALL 扩展淘汰、自动工作目录提取、自动经验提取与定时整理四组公开数据类型、共享常量 `REFINE_INSTRUCTIONS` 及服务槽 `codeagent.memory.eliminate`、`codeagent.memory.auto_workspace`、`codeagent.memory.auto_experience`、`codeagent.memory.dream`，保持 phase1/2 公开类型、事件名、payload 字段与 fail-soft 错误语义兼容。

#### Scenario: 服务槽名称与转发
- **WHEN** 实现通过对应 Service 包装转发 trait 方法
- **THEN** `Service::NAME` 分别等于约定名称且公开方法可经包装调用

#### Scenario: 精炼常量编译期共享
- **WHEN** `memory-dream` 与 `memory-experience` 引用 `REFINE_INSTRUCTIONS`
- **THEN** 二者引用同一契约常量文本，且 `memory-dream` 不依赖 `memory-experience` 实现（仅契约共享常量，无运行时调用边）

### Requirement: memory-eliminate 三级分层淘汰与提取前限额

`memory-eliminate` SHALL 读取 `autoMemoryEviction` 配置（默认 maxAgeDays=15、minRecallCount=3、protectionDays=3、maxFiles=150，非法值回退默认）；SHALL 在会话启动/目录访问时机单遍统计记忆目录 `.md` 文件数，超 `maxFiles` 时后台 fire-and-forget 执行淘汰不阻塞调用方，目录不可读静默跳过；SHALL 实现三级分层淘汰（Tier1 超龄且低召回、Tier2 放宽阈值、Tier3 保护窗口外按 lastAccessedAtMs 最旧），任何层不淘汰保护窗口内文件；SHALL 淘汰完成后对每个删除文件发 `memory-management/memory.delete{memory_dir, filename, reason}` 并输出 `memory.eviction.*`/`memory.dir_counts` 遥测；SHALL 提供同步 `enforce_memory_limit(memory_dir, signal) -> Result<EnforceLimitResult, MemoryError>`：未超限/不可读返回 `{0,[]}` 无事件，超限时按层重扫直至 ≤maxFiles 或层耗尽或 signal 取消，unlink 失败继续，扫描失败 completed 事件 remaining_count=-1，输出 `memory.enforce_limit.*` 遥测。

#### Scenario: 目录超阈值后台淘汰
- **WHEN** 记忆目录 160 个记忆文件超过 maxFiles=150
- **THEN** 触发后台分层淘汰并删除最低价值文件，每次删除发 `memory-management/memory.delete`

#### Scenario: 未超阈值或不可读
- **WHEN** 文件数 ≤150 或目录不可读
- **THEN** 不淘汰、无删除事件、不向上报错

#### Scenario: 三级阈值与保护窗口
- **WHEN** Tier1/2 无候选且存在保护窗口外最旧文件
- **THEN** Tier3 选择保护窗口外 lastAccessedAtMs 最旧文件，窗口内文件保留

#### Scenario: 同步限额等待达标
- **WHEN** 提取前调用 `enforce_memory_limit` 且目录超限
- **THEN** 同步按层重新扫描并淘汰，返回 evicted_count 与被激活 tiers_used；取消后停止并保留已删变更

### Requirement: memory-auto-workspace 门控、增量过滤与覆盖范围

`memory-auto-workspace` SHALL 按固定顺序实现 6 步门控并返回 15 项 `GateReason` 之一：首步 eligible delta 空返回 NoEligibleDelta；adaptive=false 走固定 N 轮计数；普通轮次开关关闭返回 OrdinaryDisabled；熔断/冷却返回 CircuitBreaker/Cooldown；compact 在 adaptive=true 且通过前序检查时直接 HardAttempt(CompactTrigger)；高增量 Enqueue(HighDelta)；中增量按 durable_signal > task_boundary > context_pressure > tool_calls 优先 Enqueue，无信号或低于门槛 Skip(BelowThreshold)；非法配置返回 InternalError。SHALL 预编译 10 条持久信号正则覆盖 9 组语义类；SHALL 按 covered range → runtime wrapper → memory_saved 固定顺序构造 eligible delta，covered range 端点仅一端命中时只排除端点；SHALL 维护每会话 covered range 数组与 cursor，仅成功提取后推进，compact 触发不推进，reconcile 锚点存在时校准并清理过期范围、不存在时完全重置；主 agent 已在 delta 中 Write/Edit 记忆目录时互斥跳过 fork 并推进游标。

#### Scenario: 六步决策与 15 项 reason
- **WHEN** 以不同 `GateInput` 组合调用 `evaluate_gate`
- **THEN** 按固定顺序命中并返回对应 GateDecision 与 GateReason

#### Scenario: 增量三类过滤
- **WHEN** raw delta 含 covered 区间消息、system/tool 消息、memory_saved 消息与 user/assistant 消息
- **THEN** 仅保留未被覆盖且非 memory_saved 的 user/assistant 消息，顺序不变

#### Scenario: 游标校准
- **WHEN** compact 后调用 `reconcile_memory_cursor`
- **THEN** 锚点存在时游标指向锚点并清理指向旧消息的 covered range；锚点不存在时游标完全重置

#### Scenario: 主 agent 写入互斥
- **WHEN** delta 中存在写入 auto memory 目录的 Write/Edit 工具调用
- **THEN** 不启动提取 fork，推进游标并记录 covered range

### Requirement: memory-auto-workspace 提取、熔断、工具投影与生命周期

`memory-auto-workspace` SHALL 实现入口守卫链（子 agent、memoryExtractEnabled=false、isAutoMemoryEnabled=false、远程模式、inProgress 早返回且不暂存不计数）；SHALL 在独立订阅的当前 turn end 等价事件（`LoopLifecycleWaterfall` AfterTurnEnd）触发门控+提取；SHALL 提取前同步调用 `MemoryEliminateService::enforce_memory_limit`，fail-soft 继续；SHALL 以 2000ms 预算扫描目录清单（排除规则、mtime 降序、150 截断、经 memory-stats 补 recallCount），超时跳过本轮且游标不推进；SHALL 通过可注入 fork 端口以 maxTurns=5、idle timeout 120s、工具白名单 `EXTRACTOR_ALLOWED_TOOL_NAMES` 执行提取，白名单投影覆盖 Read/Grep/Glob/Bash/Edit/Write/ToolSearch，ToolSearch 保留 defer_loading，refresh 后不泄漏全量工具，canUseTool 语义拦截越权；SHALL 成功后写 `memory_saved` 系统消息（排除 MEMORY.md）、校验 MEMORY.md 悬空指针、对主题文件发 `memory-management/memory.write{memory_dir, filename, memory_type}`、推进游标；失败游标不推进并累计熔断，连续 3 次非 abort 失败熔断 10 分钟，冷却后允许 1 次重试（清 breakerTrippedAt 不重置 failures），成功归零，abort 不计数；SHALL 订阅 `session.closed` 并 60s 超时排空挂起提取，多会话状态隔离。

#### Scenario: 提取成功链路
- **WHEN** 门控通过、目录扫描未超时、fork 产出主题文件
- **THEN** 依次执行 enforce_limit、扫描、fork、写 memory_saved、校验索引、发 memory-management/memory.write 并推进游标

#### Scenario: 失败与熔断
- **WHEN** fork 连续失败 3 次（非 abort）
- **THEN** 游标保持不动，熔断进入 10 分钟冷却；冷却期内门控 Skip(CircuitBreaker)；冷却后允许 1 次重试，成功归零，再失败重新熔断

#### Scenario: 扫描超时
- **WHEN** 目录清单扫描超过 2000ms
- **THEN** 跳过本轮且游标不推进，下轮重试

#### Scenario: idle timeout
- **WHEN** headless fork 120s 无产出
- **THEN** 终止 fork 并计入失败计数

#### Scenario: 会话关闭排空
- **WHEN** 会话关闭时存在挂起提取
- **THEN** 等待其完成或 60s 超时后清理该会话状态，不阻塞其他会话

### Requirement: memory-auto-workspace 会话记忆通道与启动注入

`memory-auto-workspace` SHALL 在 `ContextPromptService` 存在时注册 `memory` 易失 prompt section 并在 dispose 时注销；渲染回调按会话目录执行 `session_start_inject`：自动记忆开关链关闭返回 None 无磁盘副作用；开启时 ensureMemoryDirExists 幂等建目录、validateMemoryIndex 清理悬空指针（ENOENT 静默）、buildMemoryLines+buildMemoryPrompt 生成含 `## MEMORY.md` 的章节（200 行/25000 字节先按行再按换行截断并 WARNING，空入口 currently empty），不触碰 FTS5，失败 warn 降级；SHALL 加载 10 章节会话记忆模板（自定义 `~/.cac/session-memory/config/template.md`、`prompt.md` 优先，缺失或读取失败回退内置，标题与斜体说明不可变）；SHALL 实现 `buildSessionMemoryUpdatePrompt`（单次遍历替换 `{{currentNotes}}`/`{{notesPath}}`，>12000 token 追加 CRITICAL 优先保 Current State 与 Errors & Corrections，单节 >2000 列出超限章节）、`isSessionMemoryEmpty`、`truncateSessionMemoryForCompact`（每节 ≤8000 字符行边界截断并附附注）与会话笔记文件读写；休眠 gate 硬编码 false 时 AfterTurnEnd 不产生磁盘副作用；compact completed 时对有内容笔记执行截断写回。

#### Scenario: 开关关闭
- **WHEN** autoMemoryEnabled=false 或环境变量禁用
- **THEN** session_start_inject 返回 None 且不创建目录/文件

#### Scenario: 启动注入
- **WHEN** 自动记忆开启且 MEMORY.md 含悬空指针
- **THEN** 清理悬空指针、返回记忆章节文本，并注册/注销 `memory` section

#### Scenario: 会话记忆模板与提示词
- **WHEN** 自定义模板缺失或不可读
- **THEN** 回退内置 10 章节模板；update prompt 单次替换变量；空模板检测与 compact 逐章节截断符合上限与附注

### Requirement: memory-auto-experience 独立触发与三步提取

`memory-auto-experience` SHALL 独立订阅与 auto-workspace 同一 turn end 事件点，在 isAutoMemoryEnabled 与 isExperienceEnabled 门控通过后触发经验提取，与 auto-workspace 无直调边且异常仅 warn/结构化 `cac_experience_extract_error`，不影响记忆提取成果与熔断计数；SHALL 用 per-session 状态机实现 inProgress 时 coalescing 暂存 pendingContext、完成后按 MAX_TRAILING_RUNS=2 继续或丢弃；SHALL 构建三步提取提示词（强触发 9 项任一/弱触发 ≥2、无强触发且弱触发不足 3 停止；证据锚定+7 段模板+四步泛化+6 维评分 <50 放弃+Tier 映射+7 类 category；写 experience_<category>_<slug>.md 单会话上限 1 与 MEMORY.md 指针行）；SHALL 通过可注入 fork 端口（max_turns=5、工具白名单、idle timeout 120s、skip/clear 语义降级）执行提取，发现写入路径非空时发 `memory-management/memory.write`、经契约可选服务或维护端口重建索引、清理 MEMORY.md 悬空指针、追加 `experience_saved` 系统消息并打点 `cac_experience_extract_complete`；SHALL 订阅 `session.closed` 并 60s 超时排空挂起经验提取。

#### Scenario: 独立触发失败隔离
- **WHEN** 经验提取执行器失败而记忆提取正常运行
- **THEN** 经验插件仅 warn/打点，不抛错、不改变记忆提取游标/系统消息/memory.write 与熔断计数

#### Scenario: coalescing 与尾部上限
- **WHEN** 运行中再次收到 turn end，且完成后仍有 pending
- **THEN** pending 覆盖暂存并在 trailingRunCount<2 时继续运行，达到 2 后丢弃并 warn

#### Scenario: 写入后同步
- **WHEN** 提取写出 experience 文件与 MEMORY.md 指针
- **THEN** 发 memory-management/memory.write、重建索引、清理悬空指针并记录完成遥测与系统消息

#### Scenario: 会话关闭排空
- **WHEN** 会话关闭时存在挂起经验提取
- **THEN** 等待完成或 60s 超时后清理状态

### Requirement: memory-dream 调度门控、整理锁与 5 阶段整理

`memory-dream` SHALL 实现总门控 `!remote && isAutoMemoryEnabled && autoDreamEnabled`（autoDreamEnabled 默认 false）与调用方守卫（子 agent、非交互 scripted -p/bare 不触发）；SHALL 以 cheapest-first 顺序执行时间（一次 stat `.consolidate-lock` mtime，min_hours=24）→ 会话（mtime > since 的会话数 ≥5，扫描节流 10 分钟）→ 跨进程锁；SHALL 实现整理锁：mtime 距今 <1h 且 PID 存活返回被占用；mtime 距今 ≥1h 即使 PID 存活可回收；原子写入 PID 并回读验证后写者胜；rollback 清空 PID 体、回退 priorMtime，priorMtime=0 删除锁文件；SHALL 构建 5 阶段整理提示词（Orient→Gather→Consolidate→Prune→Experience Refinement），Phase 5 编译期嵌入 `REFINE_INSTRUCTIONS` 且无运行时依赖 memory-experience，约束不硬删、归档、保留 type/layer、禁止整读 JSONL、反编造、SKILL 不可变；SHALL 在 turn end 调度通过后后台创建 DreamTask（MAX_TURNS=30 窗口、5 分钟超时、operationId 幂等标识、任务结束注销）并发出 `dream.started/progress/completed/failed/aborted` 事件与 `auto_dream.*` 遥测（失败错误脱敏）；SHALL 解析前后经验索引快照与 `.archived/` 归档注释、经 memory-stats 读取反馈与低质量统计，生成并同日追加落盘 `dream-reports/YYYY-MM-DD.md`；整理落盘后本地重建经验索引与校验 MEMORY.md、清理/归并统计并发 `memory-management/memory.write`。

#### Scenario: 门控短路与 cheapest-first
- **WHEN** autoDreamEnabled=false / 远程 / autoMemory 关闭 / 子 agent / 非交互模式
- **THEN** 调度直接跳过无磁盘副作用；否则按时间→会话→锁顺序判断并在未达阈值时跳过

#### Scenario: 锁竞争与回收
- **WHEN** 两个进程并发尝试获取过期锁，或失败回退锁
- **THEN** 后写者获锁，先写者返回 None；回退清空 PID 体并恢复 priorMtime（0 时删除文件）

#### Scenario: 五阶段提示词与常量复用
- **WHEN** 调用 buildConsolidationPrompt
- **THEN** 包含五阶段说明、REFINE_INSTRUCTIONS 全文和全部约束

#### Scenario: 整理活动报告
- **WHEN** 前后索引新增/变更/消失且归档注释指向新增文件，stats 存在反馈与低质量数据
- **THEN** 正确计算 extracted/refined/archived/merged/feedback_positive/feedback_negative/skipped，生成含兜底与 Follow-up 的报告并同日追加落盘

#### Scenario: 整理落盘后同步
- **WHEN** 整理任务成功完成
- **THEN** 重建 `_experienceIndex.json`/`lexical-v1.json`、校验 MEMORY.md、清理/归并统计并对变更文件发 memory-management/memory.write，同时记录 dream.completed 与 auto_dream.completed

### Requirement: 清单、装配与静态门禁

单一 `memory_management` 逻辑插件 SHALL 只保留 `contracts/core-plugins.json` 一个条目（不登记四个/13 个 plugin_id）并更新生成目录；Cargo workspace 保持单一 `memory-management` member，bootstrap 从 `codeagent_plugin_memory_management` 接入四组件；默认装配 SHALL 按 `memory-eliminate → memory-auto-workspace → memory-auto-experience → memory-dream` 在 phase2 之后挂载且声明顺序为合法拓扑序、无晚发布重启，退役逆序先于 phase2 记忆服务；测试 SHALL 全部位于 `tests/`；环境变量 SHALL 经 `env_access.rs` 声明；外部能力缺口 SHALL 以 `TODO(memory-external: <原因>)` 记录原因、AR/设计依据、降级与解除条件。

#### Scenario: 默认装配顺序
- **WHEN** 运行默认装配顺序与无重启测试
- **THEN** 四组件首次 Active 顺序与 default_plan 声明一致且无重启

#### Scenario: 静态门禁
- **WHEN** 运行边界、测试布局、目录生成与 openspec 校验
- **THEN** 全部通过
