## ADDED Requirements

### Requirement: 记忆域五插件契约与服务槽

`context-management-contracts::memory` SHALL 扩展全局、规则、agent、经验与迁移五组数据模型、事件和服务槽，保持第一阶段类型、事件、方法签名与 `MemoryError` fail-soft 语义兼容。新增服务槽名称依次为 `codeagent.memory.global`、`codeagent.memory.rules`、`codeagent.memory.agents`、`codeagent.memory.experience`、`codeagent.memory.migration`，对应 trait 方法统一返回 `Result<T, MemoryError>` 或字符串构建结果。

#### Scenario: 服务槽名称与 trait 可达
- **WHEN** 实现通过对应 Service 包装转发 trait 方法
- **THEN** `Service::NAME` 等于约定名称且所有公开方法可经包装调用

#### Scenario: phase1 契约兼容
- **WHEN** 运行 phase1 契约与四组件测试
- **THEN** 原有事件名、payload 字段与公开类型序列化保持不变

### Requirement: memory-global 全局记忆发现与提示词段落

`memory-global` SHALL 发现 Managed（`<managed>/AGENTS.md`、rules）与 User（userSettings 开启时 `<home>/.cac/AGENTS.md`、rules）全局记忆，跳过无法读取或解析失败的文件，展开允许的 `@include`，并构建 `agentsMd` 段落；SHALL 注册 `agents_md` context-prompt 段落（priority 110，易失段）；SHALL 提供归一化后的 `is_managed_memory_path` 保护语义，命中 Managed 目录前缀返回 true。

#### Scenario: Managed/User 发现与读取失败跳过
- **WHEN** Managed 与 User 目录分别存在 AGENTS.md 与 rules 文件，且其中一个规则 frontmatter 损坏
- **THEN** 有效文件按 Managed→User 顺序返回，损坏文件被跳过且不报错

#### Scenario: agents_md 段落渲染
- **WHEN** 存在非空全局记忆并调用 `build_agents_md_section`
- **THEN** 返回包含各全局记忆正文的文本；无文件时返回空串

#### Scenario: Managed 路径保护
- **WHEN** 路径位于 Managed 目录下（含 `..` 归一化后落入）或为普通路径
- **THEN** 前者为 true，后者为 false

#### Scenario: 全局读取路径边界
- **WHEN** 传入绝对路径位于 managed/user 根目录之外（含同前缀兄弟目录）
- **THEN** `get_global_memory` 返回 `MemoryError::PathForbidden`，不读取该文件

#### Scenario: 提示词段落注册与注销
- **WHEN** 插件挂载于含 `ContextPromptService` 的上下文并随后 dispose
- **THEN** `agents_md` 段落被注册并在 dispose 后注销

### Requirement: memory-rules 条件规则与持久化元数据约束

`memory-rules` SHALL 发现项目 `.cac/rules/*.md`（与用户级规则按配置），解析 frontmatter 的 `type`、`layer`、`description`、`paths`/`globs`；SHALL 实现支持 `**`/`*`/`?`/字符类/`{a,b}` 的 glob 匹配与路径归一化（阻止 `..` 绕过），对命中上下文路径的条件规则返回匹配清单，无 globs 规则为常驻规则；缺失 `layer` 时 SHALL 按 `user`/`feedback`→persistent、其他→dynamic 兜底；`get_rule_memory` SHALL 拒绝越出规则目录的路径；`merge_preserving_metadata` SHALL 保留已有 `type`/`layer`。

#### Scenario: 条件 glob 匹配
- **WHEN** 规则 frontmatter `paths: ["src/**/*.rs"]` 且上下文路径为 `src/a/b.rs`
- **THEN** 规则命中；上下文为 `docs/a.md` 时不命中

#### Scenario: 路径遍历防护
- **WHEN** 规则文件名包含 `../secret.md`
- **THEN** `get_rule_memory` 返回 `MemoryError::PathForbidden`

#### Scenario: persistent 层兜底
- **WHEN** 规则条目无 `layer` 且 type 为 `user` 或 `feedback`
- **THEN** 有效层为 persistent；type 为 `project` 时为 dynamic

#### Scenario: 整理保留元数据
- **WHEN** 已有规则含 `type: feedback`、`layer: dynamic` 并与新正文合并
- **THEN** 合并结果保留原有 type 与 layer

### Requirement: memory-agents 三作用域路径、注入、快照与继承

`memory-agents` SHALL 实现 agentType 冒号替换、user/project/local 三作用域目录解析（REMOTE 模式 local 挂载 `projects/<canonical git root>/agent-memory-local/<agentType>`）、归一化路径归属判定、`MEMORY.md` 入口解析、记忆提示词加载、分页列表/读取/仅 project+user 删除；SHALL 在自动记忆开启且声明 memory 时去重补齐 Write/Edit/Read 并返回延迟判定系统提示词闭包；SHALL 实现 user 作用域快照三态、仅复制顶层并跳过 snapshot.json 的初始化与 `.snapshot-synced.json` 写入；SHALL 提供 canonical git root 共享的 auto-memory 目录与 `CODEAGENT3_REMOTE_MEMORY_DIR` spawn 转发辅助。

#### Scenario: 三作用域目录与冒号清洗
- **WHEN** agent_type 为 `my-plugin:my-agent`，scope 为 user/project/local
- **THEN** 目录名使用 `my-plugin-my-agent`，各自解析到对应作用域前缀；REMOTE 开启时 local 使用 projects 命名空间

#### Scenario: 路径归属防遍历
- **WHEN** 判断路径包含 `..` 且归一化后位于 agent 记忆目录外
- **THEN** `is_agent_memory_path` 返回 false

#### Scenario: 记忆工具与提示词注入
- **WHEN** tools 为 `Some(["Read","Bash"])`、memory 为 `Some(User)`、自动记忆开启
- **THEN** 返回 `Some(["Read","Bash","Write","Edit"])`；关闭开关或 tools 为 None 时原样返回

#### Scenario: 同步提示词回调后台维护
- **WHEN** 调用 `load_agent_memory_prompt` 且目录尚不存在或 `MEMORY.md` 含悬空指针
- **THEN** 同步调用先返回当前提示词；目录创建与悬空清理在后台执行，失败仅 warn，下一次提示词读取到清理后的索引

#### Scenario: 快照三态与初始化
- **WHEN** 快照存在但本地无 `.md`，或本地存在 `.snapshot-synced.json` 且 syncedFrom 早于 updatedAt
- **THEN** 分别返回 `initialize` 或 `prompt-update`；初始化仅复制顶层非 snapshot.json 文件并写 `{"syncedFrom": ...}`；快照缺失返回 `none`

#### Scenario: spawn 环境转发辅助
- **WHEN** 环境存在 `CODEAGENT3_REMOTE_MEMORY_DIR`
- **THEN** `inherited_spawn_env` 包含该键值对；未设置时返回空列表

### Requirement: memory-experience 索引、两阶段检索、反馈与预取

`memory-experience` SHALL 读写 `_experienceIndex.json` 与 `lexical-v1.json`，支持 updatedAt 双格式、低质量计数与正面标记保留、损坏自愈重建、V2 硬校验与 legacy 差异、以及旧索引低质量计数经 `memory-stats` 回填；SHALL 按 `MEMORY_RECALL_V2` 分发 V1（includes/top-1/300ms/3.5 阈值）与 V2（BM25F 五字段/top-3/2s/拒答三选一/强信号×2/同义词/错误签名+2/衰减 0.5/最小分 6.0）；SHALL 执行低质量惩罚 1→-8、2→-15、≥3 硬过滤且检索不读 stats；SHALL 提供注入格式（V2 完整小节 token 预算 2000，V1 guidanceSummary）、lastHitTracker、`memory-management/memory.recall` 与经验事件；SHALL 检测强否定 64/弱否定 12/正面 15 模式并在负面时调 `memory-stats.degrade_memory_stat` 且累加索引计数，正面只写索引标记；SHALL 实现四层预取门控、错误签名提取、非阻塞预取与 `relevant_experiences` 附件及序列化器；SHALL 订阅当前 turn end 等价事件（`LoopLifecycleWaterfall` AfterTurnEnd）执行反馈检测；SHALL 导出 `REFINE_INSTRUCTIONS` 等常量与 `build_refine_prompt`。

#### Scenario: 索引损坏自愈与字段保留
- **WHEN** `_experienceIndex.json` 损坏或 lexical 索引缺失，且已有索引条目含 low_quality_recall_count=2、positive_feedback=true
- **THEN** 触发全量重建，重建后条目保留计数与标记

#### Scenario: 低质量硬过滤
- **WHEN** 条目 low_quality_recall_count >= 3
- **THEN** 该条目在 stage1 被过滤不召回；V1/V2 均不注入

#### Scenario: V1/V2 分发
- **WHEN** `MEMORY_RECALL_V2` 未开启或设为 `on`
- **THEN** 分别走 V1 或 V2 检索路径并在超时/空查询时返回空结果与对应 exit_reason

#### Scenario: 异步真超时与取消
- **WHEN** 异步检索超过 V1 300ms / V2 2s 超时或取消令牌触发
- **THEN** 调用立即返回空 `RetrievalResult`（V1 `TimeoutStage1` / V2 `TimeoutStage2`；取消丢弃迟到结果），不阻塞主轮

#### Scenario: 检索与预取遥测
- **WHEN** 检索或预取收集完成/超时/失败
- **THEN** 输出 `cac_experience_retrieve`（result_count/is_empty/duration_ms/exit_reason 0~6）与 `cac_experience_prefetch_collected`（session_id_hash/count/duration_ms）结构化 log

#### Scenario: 反馈降级
- **WHEN** 命中路径非空、用户消息含经验引用与强否定模式
- **THEN** 调用 memory-stats 降级接口并累加索引 low_quality_recall_count；正面反馈只写 positive_feedback=true

#### Scenario: 预取门控与附件
- **WHEN** query_source 为 subagent 或问候语或无 CJK 且无空格
- **THEN** 不产生预取附件；主线程技术查询命中后产出 `relevant_experiences` 附件并可由序列化器转为用户消息

#### Scenario: 精炼常量
- **WHEN** 读取 `REFINE_INSTRUCTIONS`
- **THEN** 包含 7 步精炼、相似度权重、tier 映射、低质量惩罚、反编造与 SKILL 不可变约束

### Requirement: memory-migration 首次召回回迁

`memory-migration` SHALL 订阅 `memory-management/memory.search.first_recall` 事件并执行 ContextFS → legacy 一次性回迁；SHALL 支持反向类型映射、描述生成（aliases[0]→正文首行 100 字符→title）、写入 `<slug>.md`、`MEMORY.md` 索引按 filename 去重追加、`.migrated-to-legacy` 标记幂等与 dry-run 预览；SHALL 跳过非 active 与未知类型，单条目错误记入报告并继续，不删除原目录。

#### Scenario: 批量回迁与幂等
- **WHEN** contextfs/memories 下存在 profile、preferences、experiences 等 active 条目且无标记
- **THEN** 生成对应 legacy 类型 frontmatter 文件与 MEMORY.md 索引，写标记；再次调用返回空报告且不改写文件

#### Scenario: dry-run 无副作用
- **WHEN** `dry_run=true`
- **THEN** 返回映射与计数，但磁盘不新增文件与标记

#### Scenario: 跳过与错误继续
- **WHEN** 条目 state 非 active、类型未知或 meta/content 损坏
- **THEN** 非 active/未知计入 skipped_count，损坏记入 errors（截 200 字符），其余条目继续迁移

### Requirement: 清单、装配与边界

单一 `memory_management` 逻辑插件 SHALL 只保留 `contracts/core-plugins.json` 一个条目（不登记五个/13 个 plugin_id），生成目录 SHALL 更新；Cargo workspace 保持单一 `memory-management` member，bootstrap 从 `codeagent_plugin_memory_management` 接入五组件，默认装配 SHALL 按 `memory-global → memory-rules → memory-agents → memory-experience → memory-migration` 挂载且声明顺序为合法拓扑序、无晚发布重启；所有测试 SHALL 位于 `tests/`，生产代码 SHALL 遵循环境变量声明与插件依赖边界。

#### Scenario: 默认装配顺序
- **WHEN** 运行默认装配顺序与无重启测试
- **THEN** 新插件首次 Active 顺序与 default_plan 声明一致且无重启

#### Scenario: 静态门禁
- **WHEN** 运行边界、测试布局与目录生成检查脚本
- **THEN** 全部通过
