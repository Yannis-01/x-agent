# 记忆管理第二阶段五组件（单一 memory_management crate）设计

## Context

依据设计文档：

- `详细设计-内核-上下文-记忆管理.md`：3.1.6.3 的 `memory-global.system_prompt_assemble`、`memory-rules.conditional_rule_inject`、`memory-agents.*`、`memory-experience.*`、`memory-migration.migrate-on-recall`；3.1.6.4 组件与依赖；3.1.6.5/3.1.6.6 数据模型与接口；3.1.6.7–3.1.6.10。
- `详细设计-内核-上下文-记忆管理-记忆类型.md`：同五插件的类型、接口、DFX 与配置。
- `详细设计-内核-上下文-记忆管理-记忆治理与生成.md`：共享事件语义、配置与后续 dream 插件的常量接缝。

基线为 `feat/memory-phase1` 的 `0b7d504d4`。工作只在 worktree `.agents/worktrees/memory-phase2`、分支 `feat/memory-phase2` 内完成。

### 横切约定

- 数值字面量带类型后缀（`5_usize`、`300_u64`、`3_u32`、`0.75_f64`）。
- 生产代码不使用 `.unwrap()`/`.expect()`/`panic!()`；错误统一映射 `MemoryError` 或 fail-soft 降级；测试允许。
- 函数不超过 100 行、单文件除注释不超过 1000 行；路径/模式/字段权重优先表驱动。
- 日志仅记录流程、触发与错误；不输出提示词、消息、文件内容、用户查询或绝对路径。
- 环境变量只经 `src/env_access.rs` 的 `declare!` + `Field::new` 声明后经 `ENVIRONMENT` 读取；配置走 `SettingsProvider`/`ConfigSchemaRegistry`；特性开关走 `FeatureFlagSdk`。
- Cordis 服务调用使用 `ServiceRef::call`/`call_async`；业务模块保持可同步测试的纯函数与同步 API，异步边界在插件适配/预取处。
- 测试全部放 `tests/`：`tests/unit/` 与源模块相对路径一致，集成测试 `tests/<snake_case>.rs`，插件生命周期 `tests/plugin.rs`，工厂归属 `tests/contract.rs`。
- 提交标题 `[Feature] ...`，遵循 `.gitmessage` 与 `commit-msg` 钩子；不创建 PR、不 squash。

### 知识路由

`routed_skills: ["test-driven-development"]`（当前环境未提供 `rb-knowledge-routing` 技能入口，按等价流程在 tasks 中逐任务先写失败测试再实现，并保持 rustfmt/rustdoc/clippy 约束）。

### 架构适配说明

1. 当前 `agent-loader` 没有独立插件/契约入口；子代理定义由 `subagent-management-contracts` 解析，`agent-runtime` 没有 agent-memory snapshot 组件。`memory-agents` 按设计持快照三函数接口并自带可独立测试的默认实现；agent 定义加载钩子、子代理系统提示词/工具注入的宿主接线与 teammate spawn env 转发属于其他业务域插件，无法在本责任田修改，记录外部 TODO。
2. `memory-global` 与 `memory-rules` 设计上没有对外 HTTP 路由，只发布本地服务并由 `memory-workspace`/提示词链路消费。
3. 经验检索当前接口以 Rust 同步文档/索引语义实现，超时与 stage2 并行加载在异步检索入口用 `tokio::time::timeout` 与并发任务实现；`UserMessage` 合成文本在附件管线中以 `relevant_experiences` 文本附件表达，经当前 `ContextAttachmentsService` 序列化器转为模型消息。
4. 反馈检测订阅当前 `LoopLifecycleWaterfall` 的 `AfterTurnEnd` 阶段，从 `payload.turn.messages` 提取用户文本；等价于设计中的 agentloop turn end 事件点，不修改 agent-runtime。
5. `memory-experience` 中 V2 开关通过 `MEMORY_RECALL_V2` 环境变量声明读取；`experienceEnabled` / `autoMemoryEnabled` 通过 `SettingsProvider` 注册字段并解析，环境总开关仍按设计优先。

## 决策

### D1 契约扩展（context-management-contracts::memory）

在既有本地 `memory` 模块新增五插件的数据模型、事件与服务槽，保持 phase1 类型/事件/方法签名不变：

- 类型：`AgentMemoryScope`、`SnapshotAction`、`SnapshotCheckResult`、`SnapshotMeta`、`SyncedMeta`、`CustomAgentDefinition`、`PendingSnapshotUpdate`；`ExperienceCategory`、`ExperienceNature`、`TierLevel`、`ExperienceIndexEntry`、`ExperienceIndex`、`LexicalIndexStats`、`LexicalIndex`、`ExperienceDocument`、`RelevantSection`、`RankedExperience`、`RetrievalResult`、`FeedbackType`、`FeedbackResult`、`ExperienceRetrieveOptions`、`ExperienceListItem`、`ExperienceListResult`、`ExperienceFile`、`ExperienceFrontmatterMeta`；`MigrationReport`、`MigrationError`、`MigrationMapping`；`MemoryGlobalConfig`/`MemoryAgentsConfig` 配置快照可在对应子模块内定义，不污染公共类型。
- 事件：保留 `memory-management/memory.write`、`memory-management/memory.delete`、`memory-management/memory.recall`、`memory-management/memory.search.first_recall`；新增 `memory-management/memory.experience_inject.completed`、`memory-management/memory.experience_feedback.applied` 本地 Cordis 事件（payload 含 `injected_count`/`text_length`、`feedback_type`/`target_files`），不改变现有 SSE 名称与字段。
- 服务槽与 trait：`MemoryGlobalService`（`codeagent.memory.global`，`MemoryGlobalApi`）、`MemoryRulesService`（`codeagent.memory.rules`，`MemoryRulesApi`）、`MemoryAgentsService`（`codeagent.memory.agents`，`MemoryAgentsApi`）、`MemoryExperienceService`（`codeagent.memory.experience`，`MemoryExperienceApi`）、`MemoryMigrationService`（`codeagent.memory.migration`，`MemoryMigrationApi`）。所有方法返回 `Result<T, MemoryError>`（字符串构建类返回 `String`）。
- `MemoryError` 沿用 phase1 变体与 fail-soft 语义；不新增外部依赖。

### D2 memory-global

- 配置：`home_dir`（默认系统 home）、`memory_base`（`CODEAGENT3_REMOTE_MEMORY_DIR` 或 `<home>/.cac`）、`managed_dir`（`<memory_base>/managed`）、`include_external`（默认 false，fail-closed）、`user_settings_enabled`。
- 发现顺序：Managed（`managed/AGENTS.md`、`managed/rules/*.md`、`managed/.cac/rules/*.md`）→ User（`user_settings_enabled` 时 `<home>/.cac/AGENTS.md`、`<home>/.cac/rules/*.md`、`<home>/.cac/.cac/rules/*.md`）。相对路径 `@include` 展开；`@include external` 在 User 层按 AR-GLOB-01 恒放行，其他层按 `include_external` fail-closed（沿用 phase1 的外部审批 TODO，不伪装新实现）。
- 读取/解析失败跳过单个文件；文件内容去 frontmatter 与 HTML 注释；填充 `MemoryFileInfo`（type Managed/User、globs、mtime）。
- `build_agents_md_section` 将 Managed/User 的 AGENTS.md 与规则正文按发现顺序拼接；空白结果返回空串。
- `is_managed_memory_path(path)` 归一化路径（含 `..`）后判断是否位于 Managed 目录前缀内（大小写按平台规则），同时导出独立函数供保护调用；`memory-workspace` 既有删除白名单已拒绝 Managed，回归验证。
- 插件在 `ContextPromptService` 存在时注册 `agents_md` 段落（priority 110，易失段每次重算），注销时移除；无提示词服务时仅发布服务并降级。
- 环境变量仅通过 `src/env_access.rs` 声明 `CODEAGENT3_REMOTE_MEMORY_DIR` 并读取；配置层通过 `SettingsProvider::read_user` 读取来源启停状态（失败回退默认启用）。

### D3 memory-rules

- 发现 `<directory>` 向上找到第一个 `.cac` 项目目录（或 git root）下的 `.cac/rules/*.md`；也兼容直接传入 `.cac` 目录与用户级 `<home>/.cac/rules/*.md`（按请求目录的项目/用户两级，userSettings 门控由服务配置控制）。
- frontmatter 解析 `type`、`layer`、`description`、`paths`/`globs`；缺失 `layer` 时按 AR-RULES-02 兜底：`user`/`feedback` → persistent，其余 → dynamic。
- 条件规则 globs 匹配实现纯函数 `match_glob(pattern, relative_or_absolute_path)`：支持 `**`、`*`、`?`、字符类与 `{a,b}`，路径分隔符统一 `/`，Windows 大小写归一，先归一化消除 `..`。`match_conditional_rules(directory, context_paths)` 返回命中规则；无 globs 的规则为常驻规则，不进入条件命中集合。
- `list_rule_memories` 返回全部规则文件（含条件规则，面板固定包含）；`get_rule_memory` 对文件名归一化并校验位于规则目录内，越界返回 `PathForbidden`。
- persistent 层排除不在 rules 插件产生检索边：`memory-workspace` 召回列表已传 `exclude_types` 含 `persistent`；本插件提供 `is_persistent_rule`/`effective_layer` 辅助与测试，规则内容作为普通记忆源由 workspace/index 链路召回。
- 与 `memory-workspace` 协同：workspace 插件可选注入 `MemoryRulesService`，在附件收集阶段按当前消息/提示词中出现的路径与项目目录匹配条件规则，追加 `conditional_rules` 文本附件（注册序列化器）并按需读取规则正文。未挂载 rules 时行为不变（零强依赖）。
- 整理保留 frontmatter `type`/`layer`：提供 `merge_preserving_metadata(existing, incoming)` 纯函数供后续 dream 整理复用（保留已有 type/layer，除非 incoming 显式改变且校验合法）；不修改文件之外的状态。

### D4 memory-agents

- 配置：`home_dir`、`memory_base`、`remote_memory_base`（`CODEAGENT3_REMOTE_MEMORY_DIR` 是否设置）、`project_dir` 由请求 directory 推导（向上找第一个 `.cac` 目录，否则 canonical git root，否则目录本身）、`auto_memory_enabled`（默认开关链）、`include_external` 沿用 fail-closed。
- 路径解析：
  - `sanitize_agent_type_for_path` 将 `:` 替换为 `-`，拒绝空、绝对路径、`..` 段。
  - `get_agent_memory_dir(agent_type, scope, directory)`：user=`<memory_base>/agent-memory/<agentType>/`；project=`<project_config_dir>/agent-memory/<agentType>/`；local=REMOTE 时 `<memory_base>/projects/<sanitize(canonical_git_root)>/agent-memory-local/<agentType>/`，否则 `<project_config_dir>/agent-memory-local/<agentType>/`。
  - `get_agent_memory_entrypoint` = `<dir>/MEMORY.md`。
  - `is_agent_memory_path(path, directory)` 先 lexical normalize（阻止 `..` 绕过）再前缀匹配三作用域目录；不用于删除白名单。
  - `get_memory_scope_display` 返回人类可读作用域名（user/project/local 对应文本）。
- `load_agent_memory_prompt(agent_type, scope, directory)`：同步构建提示词，使用与 workspace 一致的五类记忆说明与 `## MEMORY.md` 内容（复用契约/本地最小格式化，不依赖 workspace 插件实现）；fire-and-forget 语义通过插件的后台任务/旁路执行确保目录创建与 `validate_memory_index` 不阻塞；同步方法内确保目录存在与索引校验失败仅 warn。scopeNote 按设计三条英文文案。
- `list_agent_memories`/`get_agent_memory`/`delete_agent_memory`：分页（limit ≤500，offset 默认 0）；读取先归一化并在目标目录内；删除只允许 project/user 作用域（local/REMOTE 返回 `PathForbidden`），成功后经事件发射器发 `memory-management/memory.delete`。
- 子代理记忆工具注入：`inject_memory_tools(tools, memory)` 在 `auto_memory_enabled`、`memory.is_some()`、`tools.is_some()` 时补齐 `Write`/`Edit`/`Read`（去重保序）；未声明 tools 原样返回。`create_system_prompt_getter(base, agent_type, memory, directory)` 返回闭包：每次调用重新判定开关与 memory，成立则 `base + "\n\n" + load_agent_memory_prompt(...)`，否则原样返回。
- 快照：`get_snapshot_dir_for_agent` = `<project_config_dir>/agent-memory-snapshots/<agentType>/`；`check_agent_memory_snapshot` 三态：`snapshot.json` 缺失/解析失败→`none`；本地记忆目录无 `.md`→`initialize`（附 `updatedAt`）；`.snapshot-synced.json` 缺失或 `syncedFrom < updatedAt`→`prompt-update`（附新时间戳）；否则 `none`。`initialize_from_snapshot` 递归建本地目录，仅复制快照顶层文件（跳过 `snapshot.json`），写 `.snapshot-synced.json`（`syncedFrom`），复制/写失败 warn 不阻断。`initialize_agent_memory_snapshots` 仅处理 `memory=user` 的 agent，并发检查，initialize 立即初始化，prompt-update 写入 `pending_snapshot_update`。
- 上下文提示词章节：在 `ContextPromptService` 可用时注册 `agent_memory` 段落（priority 120，易失段），按会话 cwd 渲染 agent 记忆指引/目录信息；注销移除。
- teammate 继承：导出 `TEAMMATE_INHERITED_ENV` 常量和 `inherited_spawn_env()`，转发存在的 `CODEAGENT3_REMOTE_MEMORY_DIR`；auto-memory 路径按 canonical git root 共享（`resolve_auto_memory_dir` 复用 canonical root 规则）。

### D5 memory-experience

- 配置与开关：`MEMORY_RECALL_V2`（`on`/`1`/`true` 启用，声明读取）；`experienceEnabled` 与 `autoMemoryEnabled` 经 `SettingsProvider` 读取并注册字段，自动记忆总开关链含 `CODEAGENT3_DISABLE_AUTO_MEMORY`/`CODEAGENT3_SIMPLE`/`CODEAGENT3_REMOTE` 规则（通过 env_access 声明）。`ExperienceConfig` 支持测试注入。
- 索引：
  - `_experienceIndex.json` 与 `lexical-v1.json` 双格式：`updatedAt` 以 `serde_json::Value` 承载（legacy 字符串 / V2 epoch 毫秒数字）；字段兼容 camelCase/snake_case；`low_quality_recall_count` 与 `positive_feedback` 缺省 0/false 并在重建时保留。
  - `read_experience_index`：缺失返回空且 `corrupted=false`；JSON 损坏返回空且 `corrupted=true`；`is_index_corrupted` 检查标志。索引损坏/缺失或 lexical 缺失时调用重建并重读（自愈）；首次读取发现旧索引条目缺 `low_quality_recall_count` 字段时经 `MemoryStatsService::read_memory_stats` 回填并落盘；stats 失败按空映射回填 0。
  - `rebuild_index`（V2）：扫描 `experience_*.md`，严格校验 `type=experience` 且 category/nature/tier 必填；白名单外字段 warn 不阻塞；保留已有 `updatedAt`/低质量计数/正面标记；写双索引，`compute_index_stats` 计算 df/avgFieldLength/totalEntries，archivedCount 恒 0，无锁。
  - `rebuild_experience_index`（legacy）：不校验 type、tier 缺省 B、title 回退 name、`quality_score`/`qualityScore` 双别名；updatedAt 字符串（frontmatter updated_at 或文件 mtime）；统计 `.archived/<category>/` 归档数；文件锁重试 3 次；按 `LOW_QUALITY_PENALTY` 扣减 qualityScore（下限 0），保留低质量计数与正面标记。
- 预处理与检索：
  - 查询预处理：大小写归一、ASCII 词（长度>1）、CJK 二元组/有效词、停用词与 P1 疑问词过滤、强信号 token 识别、错误签名加入 token；`filtered_tokens` 少于 2 或为空→`empty_query`；同义词表约 60 组（中英）只扩展 problemPatterns/keywords 语义匹配，强信号不扩展。
  - V1（flag off，300ms）：仅当 knownTerms/keywordCandidates 均非空；加载 `_experienceIndex.json`；includes 匹配 weights problem_patterns=3.0/keywords=2.0/category=1.5/title=1.0/path=0.5；tier boost S/A/B/C/D=2.0/1.5/1.2/1.0/0.8 与 quality_score_factor=0.01；低质量惩罚 1→-8、2→-15、≥3 硬过滤；stage1 ≥3.5；stage2 加载 top-1 全文重排；MIN_FINAL_SCORE=6.0。
  - V2（flag on，2000ms）：加载 `lexical-v1.json`；BM25F 五字段 FIELD_WEIGHTS、k1=1.2/b=0.75；拒答门槛三选一（≥2 distinct token 命中 / ≥1 强信号命中 / BM25F 总分 ≥5.0），否则 `rejection_threshold`；强信号字段分与总分 ×2；错误签名即时反思 +2.0；低质量同阶梯与 ≥3 硬过滤；stage1 >0；top-5 并行加载全文；小节权重 SECTION_WEIGHTS 重排；衰减约束候选 score ≥ top1×0.5；top-3；MIN_FINAL_SCORE=6.0。
  - 检索结果结构 `RetrievalResult` 含 exit_reason 编码（0~6）与计数；超时返回空结果并不阻塞；`retrieve_experiences` 通过服务返回。
  - 注入：V2 注入完整小节（做法→关键信号→场景→证据），字符预算按 token≈chars/4 控制 `INJECT_TOKEN_BUDGET=2000`；V1 仅 guidanceSummary（"做法/下次更快"小节首行）。命中记录 lastHitTracker（进程级单值），发 `memory-management/memory.recall`（source=`experience`）和 `memory-management/memory.experience_inject.completed`。
- 反馈：`detect_feedback` 先做经验引用前置检查（"经验"或 referral 模式），再扫描强否定 64 / 弱否定 12 / 正面 15 模式；弱否定无显式引用时 fall-through 扫描正面。`apply_feedback` hit_paths 为空跳过；负面调用 `memory-stats.degrade_memory_stat`（best-effort）并累加索引条目 `low_quality_recall_count`（≥3 硬过滤）；正面仅写索引 `positive_feedback=true`（不调 stats）；写索引加文件锁并保留其它条目；处理完发 `memory-management/memory.experience_feedback.applied`。
- 每轮预取门控：自动记忆/经验开关 → query_source（仅 main/repl_main_thread/sdk 主线程，fork/subagent/compact 拒绝）→ 长度（CJK trim≥4 或英文含空格）→ 非技术查询（6 组 greeting 模式 + 技术关键词，短查询无技术词拒绝）→ 提取最近错误签名（tool_result 错误/非零 exitCode 中错误码或 CLI flag，否则前 50 字符）→ 检索与 `relevant_experiences` 附件。非阻塞预取按会话存句柄，收集点消费已就绪结果或顺延下轮；注册 `relevant_experiences` 序列化器；监听 `AttachmentCollectEvent`；订阅 `LoopPromptWaterfall` 启动预取（与 workspace 并行）；`LoopLifecycleWaterfall` 的 `AfterTurnEnd` 触发反馈检测与 `apply_feedback`。
- 列表/读取/删除：`list_experiences` 按索引 updatedAt 降序分页；`get_experience` 归一化校验目录边界；`delete_experience` 删除文件、更新索引并发 `memory-management/memory.delete`。
- 常量接缝：导出 `REFINE_INSTRUCTIONS`（7 步 + 相似度权重/tier 映射/低质量惩罚/反编造/SKILL 不可变/归档不硬删约束）、`SIMILARITY_WEIGHTS`、`SIMILARITY_MERGE_THRESHOLD=0.75`、`SIMILARITY_OVERLAP_THRESHOLD=0.45`、`TIER_THRESHOLDS`、`QUALITY_SCORE_DIMENSIONS`、`UTILITY_SCORE_DIMENSIONS`、`EXPERIENCE_FRONTMATTER_FIELDS`、`LOW_QUALITY_PENALTY`、`FIELD_WEIGHTS`、`BM25F_PARAMS`、`SCORING_WEIGHTS`、`BOOSTING`、`SECTION_WEIGHTS`、`build_refine_prompt`。

### D6 memory-migration

- 触发：插件订阅 `memory-management/memory.search.first_recall` 事件，收到 `payload.memory_dir` 后调用迁移；进程内首次触发后事件再到达也走幂等标记快速返回，失败仅 warn 不中断检索。
- 查找 `contextfs/memories`：若存在 `<memory_dir>/contextfs/memories` 或 `<memory_base>/contextfs/memories` 则处理；已存在 `.migrated-to-legacy` 标记（memories 目录或其父 contextfs 目录）返回空报告，不改磁盘。
- 扫描结构 `<type>/<slug>/`：读取 `.meta.json` 与 `content.md`；`.meta.json` 缺失/坏 JSON 或 `content.md` 缺失记入 `errors`（错误信息截 200 字符）并继续；`state` 非 `active`（缺省 active）或类型未知计入 `skipped_count`。
- 类型反向映射：`profile→user`、`preferences→feedback`、`entities|events→project`、`experiences→experience`、`tools|skills→reference`。
- 描述生成：`aliases[0]`（非空）→ 正文首行截 100 字符 → title。
- 写入 `<memory_dir>/<slug>.md`：frontmatter 含 `type`、`description`（可保留 meta 中 layer/globs 字段）与正文；`MEMORY.md` 追加 `- [title](slug.md) — description`，按 filename 去重（已有同目标 filename 不重复追加）。
- `dry_run=true` 只返回映射/计数/跳过/错误，不写文件、不写标记、不改 MEMORY.md。
- 迁移成功写 `.migrated-to-legacy` 标记；原 `contextfs/` 目录保留不删；返回 `MigrationReport` 完整明细。
- 服务槽 `MemoryMigrationService` 暴露 `migrate_contextfs_to_legacy(memory_dir, dry_run)`、`dry_run_contextfs_to_legacy(memory_dir)` 与 `is_migrated(memory_dir)`；插件同时提供事件订阅。

### D7 第一阶段协同扩展

- `memory-workspace` 可选注入 `MemoryRulesService`（`InjectSpec::optional`）：在 `AttachmentCollectEvent` 收集阶段按 `payload.messages` / prompt 中的路径调用 `match_conditional_rules`，追加 `conditional_rules` 附件；注册 `conditional_rules` 序列化器；无 rules 服务时不改变既有行为。`MemoryWorkspace` 保持现有公开 API，增加可选规则装配与收集方法。
- `memory-workspace` 的 `exclude_types` 保持 phase1 行为：`memory_layer_filter=true` 时传 `{"persistent"}`，由 FTS5 排除 persistent/无 layer 的 user/feedback；补充规则条件召回相关测试，确保 phase1 既有测试零回归。
- `memory-stats` 已提供 `degrade_memory_stat`/`read_memory_stats` 满足 experience 依赖，不改变其实现（必要时测试覆盖）；`memory-index-fts5` 已跳过 experience、清理旁表，不改变其行为。
- `memory-search.first_recall` 事件已存在，migration 订阅；phase1 的首次召回发射保持。

### D8 清单、装配与外部 TODO

- `contracts/core-plugins.json` 保持单一 `memory_management` 条目（domain `context-management`，directory `crates/core/plugins/context-management/memory-management`，package `codeagent-plugin-memory-management`，delivery `mvp`），不登记五个/13 个 plugin_id；运行 `python -B scripts/generate_core_plugin_catalog.py` 生成目录。
- Cargo workspace 不新增 crate，维持单一 `memory-management` member；`bootstrap-runtime` 从 `codeagent_plugin_memory_management` 引入五个组件并在 phase1 组件之后按顺序挂载：`memory-global → memory-rules → memory-agents → memory-experience → memory-migration`；退役顺序逆序先于记忆基础服务。`bootstrap-plan` 在 `MemoryWorkspaceService` 之后声明对应条目及依赖（FileSystemService、ContextPromptService、ContextAttachmentsService、MemoryStatsService、SessionService 等提供方先于消费方）确保无晚发布重启。
- 外部阻塞 TODO（本阶段允许且逐条记录）：
  - `TODO(memory-external: agentloader/subagent/agent-runtime 契约缺口)`：`memory-agents` 快照三函数按设计归属 agent-runtime 域组件，但当前 `agent-runtime-contracts` 无快照端口、`agent-loader` 无定义加载钩子；本插件持有 `AgentMemorySnapshotPort` 接口并给出默认实现与三态测试，当前降级为服务内初始化；解除需在 agentloader/agent-runtime 契约增加加载钩子与快照端口并由对应插件调用 `initialize_agent_memory_snapshots`。
  - `TODO(memory-external: agent-team/subagent spawn 环境转发接线)`：设计 AR-AGM-T01 的 pane teammate spawn 环境变量转发位于 `agent-team`/`subagent` 域；本插件导出 `TEAMMATE_INHERITED_ENV`/`inherited_spawn_env` 辅助与 canonical git root 共享测试，但无法修改其他业务域插件；解除需由 agent-team/subagent spawn 路径调用该辅助转发 `CODEAGENT3_REMOTE_MEMORY_DIR`。
  - `TODO(memory-external: 子代理首轮提示词/工具注入宿主接线)`：AR-AGM-S01..S04 定义的自定义子代理加载链路位于 subagent/agent-runtime 域，本插件提供 `inject_memory_tools` 与 `create_system_prompt_getter` 并测试；当前未自动挂入子代理执行；解除需在子代理定义加载/系统提示词闭包调用本服务方法。
  - 沿用第一阶段两个外部 TODO（工具域 `is_memory_file` 消费、`@include external` 按请求目录审批查询），memory-global 同样以 `include_external` fail-closed 降级，不伪装审批已实现。

### D9 主会话检视修复（验收反馈）

1. `memory-global` 路径安全（AR-GLOB-01 / 安全路径约束）：`resolve_memory_path` 对绝对路径先归一化并校验必须位于 managed 或 user 根目录内，根外绝对路径（即使不含 `..`）一律返回 `MemoryError::PathForbidden`；相对路径拒绝 `ParentDir`/`RootDir`/`Prefix`；新增根外临时文件与同前缀兄弟目录拒绝回归测试。
2. `memory-experience` 真超时与取消（AR-EXP-R09 / AR-EXP-R13）：新增 `MemoryExperience::retrieve_experiences_async(query, memory_dir, options, cancel)`：阻塞检索在 `spawn_blocking` 中执行，外层用 `tokio::select!` + `tokio::time::timeout` 在 V1 300ms / V2 2s（可配置注入）到期时立即返回空 `RetrievalResult`（V1 `TimeoutStage1`、V2 `TimeoutStage2`），或收到取消令牌时丢弃迟到结果并返回空结果；`PendingPrefetch.cancel`、`payload.cancellation`（ESC/轮次取消）、会话关闭与替换预取均取消子任务并丢弃结果，不阻塞主轮；同步 API 保留并有界超时检查用于直接调用。测试通过可控 `retrieval_delay_ms` 慢路径验证真实超时耗时、exit_reason 与取消快速返回。
3. `memory-experience` 遥测（AR-EXP-R13 / 3.1.6.7）：新增 `telemetry.rs`，以 `tracing` 结构化事件等价承载（本仓无 observability.emit 业务端口）：`cac_experience_retrieve` 字段锁定 `result_count/is_empty/duration_ms/exit_reason`（编码 0~6，V2 总超时固定 4=`timeout_stage2`），同步/异步所有退出路径均打点；预取收集点追加 `cac_experience_prefetch_collected`（`session_id_hash/count/duration_ms`，不记录明文 session id/路径/内容）；注入侧继续经 `memory-management/memory.experience_inject.completed` 事件上报；`cac_experience_extract_error` 归属第三阶段 `memory-auto-experience` 提取链路，本阶段无提取发射点，按设计留待后续阶段接入。
4. `memory-agents` 同步回调约束（AR-AGM-L01/L03）：`load_agent_memory_prompt` 先同步构建并返回提示词，随后用后台线程 fire-and-forget 执行目录创建与 `MEMORY.md` 悬空指针校验，失败仅记录 warn（固定消息+error kind，不打印路径/内容）；快照初始化内的索引校验失败也仅 warn；新增首次提示词仍见悬空行、后台清理后下次提示词干净、目录后台创建及目录创建失败不阻断提示词的回归测试。
5. 外部 TODO 复核：phase2 三个 agent TODO 分别对应 AR-AGM-SN01..SN05（agentloader/agent-runtime 无加载钩子/快照端口）、AR-AGM-T01/T03（agent-team/subagent spawn 路径属其他责任田）、AR-AGM-S01..S04（子代理定义加载/系统提示词闭包接线属其他责任田）；phase1 两个 TODO 为工具域 `is_memory_file` 消费（AR-MEM-MD01..MD05）与 `@include external` 按请求目录审批（AR-WS-FP05/AR-GLOB-03，memory-global fail-closed 沿用）。均已在源码注释写明 AR 编号、当前 workaround 与解除条件，无范围内偷懒 TODO。

## 文件结构

| 文件/目录 | 作用 | 依据 |
|---|---|---|
| `crates/core/contracts/context-management-contracts/src/memory/{common,memory_global,memory_rules,memory_agents,memory_experience,memory_migration}/` | 五组件类型、通知事件、服务槽 | 3.1.6.5/3.1.6.6 |
| `crates/core/plugins/context-management/memory-management/src/memory_global/` | 全局发现/提示词/Managed 保护 | AR-GLOB-01–03 |
| `crates/core/plugins/context-management/memory-management/src/memory_rules/` | 规则发现/条件 globs/元数据保留 | AR-RULES-01–04 |
| `crates/core/plugins/context-management/memory-management/src/memory_agents/` | 三作用域路径/提示词/工具注入/快照/teammate 辅助 | AR-AGM-M/L/S/SN/T |
| `crates/core/plugins/context-management/memory-management/src/memory_experience/` | 索引/V1V2 检索/反馈/预取/常量 | AR-EXP-R/F/I/RF/PG |
| `crates/core/plugins/context-management/memory-management/src/memory_migration/` | ContextFS 回迁/幂等/dry-run | AR-MIG-01–07 |
| `crates/core/plugins/context-management/memory-management/src/memory_workspace/{recall.rs,...}` 与 `src/plugin/memory_workspace/` | 条件规则协同与序列化器 | AR-RULES-01/AR-WS-RP |
| `contracts/core-plugins.json`、`core-plugin-catalog` | 插件清单与生成目录 | 门禁 |
| `crates/core/bootstrap-plan/src/default_plan.rs`、`crates/core/bootstrap-runtime/src/service/runtime_plugins.rs` | 装配顺序与退役 | 启动无重启门禁 |

## Test Design

| 用例 | 期望值（字面量锁定） | 来源 |
|---|---|---|
| 服务槽名称 | `codeagent.memory.global/rules/agents/experience/migration` | 3.1.6.6 |
| 全局发现 | Managed AGENTS.md/rules 与 User AGENTS.md/rules 类型、顺序、缺失无错；`agents_md` 节含内容；Managed 路径保护 true、普通路径 false | AR-GLOB-01–03 |
| 全局路径安全 | 绝对路径指向根外临时文件、同前缀兄弟目录返回 `PathForbidden`；根内绝对路径可读，根外不存在无泄漏 | AR-GLOB-01 / 安全路径约束 |
| agent 同步回调 | 首次提示词先返回（可见旧悬空指针），目录创建/索引清理后台执行且下次提示词干净；后台目录创建失败不影响提示词 | AR-AGM-L01/L03 |
| 条件 globs | `src/**/*.rs` 命中 `src/a/b.rs`；`*.md` 不命中 `src/a.md`；`{a,b}.ts` 命中；`..` 归一 | AR-RULES-01 |
| persistent 兜底 | 无 layer 的 `user`/`feedback`→persistent，`project`→dynamic；显式 layer 优先 | AR-RULES-02 |
| agent 路径 | 三作用域目录解析、`my-plugin:my-agent`→`my-plugin-my-agent`、REMOTE local 路径、`..` 路径归属 false | AR-AGM-M01–M04 |
| agent 工具/提示词 | 去重补齐 Write/Edit/Read、未声明 tools 原样、关闭开关原样、开启追加 `\n\n` + prompt | AR-AGM-S01/S02 |
| 快照三态 | 缺失 none；本地无 .md initialize；synced 缺失/旧 prompt-update；初始化只复制顶层并跳过 snapshot.json、写 synced；并发只处理 user | AR-AGM-SN01–SN05 |
| 索引双格式 | legacy updatedAt 字符串、V2 updatedAt 数字保留；缺字段兼容；损坏时重建；`low_quality_recall_count`/`positive_feedback` 重建保留；硬校验丢弃缺字段经验；冗余字段不阻塞 | AR-EXP-I01–I08 |
| V1/V2 评分 | V1 stage1 阈值 3.5、top-1；V2 500 分门槛三选一、强信号×2、同义词语义字段、错误签 +2、衰减 0.5、top-3、MIN 6.0 | AR-EXP-R01–R09/R14 |
| 异步超时/取消 | 可控慢路径下 V1 60ms 返回空+`TimeoutStage1`、V2 60ms 返回空+`TimeoutStage2` 且总耗时远小于延迟；取消令牌立即返回空并丢弃迟到结果 | AR-EXP-R09/异常表 |
| 遥测字段 | `cac_experience_retrieve` 的 result_count/is_empty/duration_ms/exit_reason（0~6 映射）；预取收集字段 count/duration_ms/session_id_hash 稳定且不暴露明文 | AR-EXP-R13/3.1.6.7 |
| 低质量阶梯 | 计数 0 不扣；1→-8；2→-15；≥3 硬过滤；检索不读 memory-stats | AR-EXP-R07/F03 |
| 反馈检测 | 无经验引用返回 None；强/弱否定与正面匹配；弱否定无引用 fall-through 正面；hit_paths 空跳过；负面调 degrade 并 +1 索引；正面只标 positive | AR-EXP-F01–F08 |
| 预取门控 | fork/subagent/compact 拒绝；CJK<4 且无空格拒绝；问候拒绝；技术查询通过；错误签名提取 | AR-EXP-PG01–PG04 |
| 迁移 | 类型映射五种；描述 aliases→首行 100 字符→title；MEMORY.md 去重；标记幂等空报告；dry-run 不落盘；非 active/未知跳过；单条错误继续 | AR-MIG-01–07 |
| 插件生命周期 | 五插件 descriptor/factory 归属、服务发布与 dispose 退役、依赖缺失降级 | developer-guide 3.2 |

## 验证

`cargo fmt --all -- --check`、单一 crate 五新子模块与 phase1 回归 `cargo test`、`cargo check --workspace --all-targets --locked`、受影响目标 `cargo clippy --all-targets --no-deps -- -D warnings`、`python -B scripts/check_plugin_boundaries.py`、`python -B scripts/check_test_layout.py`、`python -B scripts/generate_core_plugin_catalog.py --check`、`openspec validate memory-phase2-quick --strict`、rb-verify 等价流水线。
