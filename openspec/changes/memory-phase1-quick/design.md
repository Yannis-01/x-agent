# 记忆管理第一阶段四组件（单一 memory_management crate）设计

## Context

依据设计文档：

- `详细设计-内核-上下文-记忆管理.md`：3.1.6.1、3.1.6.3（workspace、index-fts5、recall、desc-only、stats、scan、index_validate、entrypoint_truncate、prompt_assemble、auto_memory_write、memory_detection）、3.1.6.4、3.1.6.5、3.1.6.6、3.1.6.7–3.1.6.10。
- `详细设计-内核-上下文-记忆管理-记忆类型.md`：workspace 数据模型/接口/DFX。
- `详细设计-内核-上下文-记忆管理-记忆治理与生成.md`：事件三要素与共享统计约定。

当前仓库基线为 `feat/session-message-params` 的 `4bda2cd8e`。工作只在新 worktree `feat/memory-phase1` 内进行。

### 横切约定

- 数值字面量使用类型后缀（如 `5_usize`、`6400_usize`、`61_440_u64`）。
- 生产代码不 `.unwrap()`/`.expect()`/`panic!()`；错误用 `MemoryError` 和 fail-soft 降级。测试可用 `unwrap`。
- 函数 ≤100 行、单文件除注释 ≤1000 行；规则与类型分派优先表驱动。
- 日志只记流程、触发与错误；不打印提示词、文件内容、绝对路径。路径诊断用稳定错误码或长度/计数。
- 环境变量全部在 `src/env_access.rs` 用 `declare!` + `Field::new` 声明后经 `ENVIRONMENT` 读取；配置走 `configuration-and-feature-flags-contracts`，特性开关走 `FeatureFlagSdk`。
- 测试全部在 `tests/`；单元测试放 `tests/unit/` 并通过源模块 `#[cfg(test)] #[path = "..."]` 声明入口；集成测试放 `tests/<snake_case>.rs`。
- Cordis 服务发布与调用遵循 `ServiceRef::call`/`call_async`；各组件 Cordis 适配入口统一位于 `src/plugin/<module>/`，顶层 `src/plugin.rs`/`src/plugin/factory.rs` 满足 SSOT；crate 内所有组件共享单一 logical plugin `memory_management`。

### 架构适配说明

设计稿以进程内同步接口描述（`find_relevant`、`read_memory_stats`、`list_memory_files` 等）。本仓当前 Cordis 服务与配置提供方为异步，因此：

1. 跨插件业务方法保留设计中的同步签名与同步结果类型，便于直接单元测试；它们使用本机同步文件/SQLite 原语完成短临界区 I/O。
2. Cordis 依赖声明仍注入 `FileSystemService`、`MemoryIndexService`、`MemoryStatsService`、`HttpServerService`、配置服务等，以保持目标态依赖拓扑与装配顺序；插件在需要异步配置读取的入口（HTTP/预取）经 `SettingsProvider` 与 `FeatureFlagSdk` 读取后传入同步领域逻辑。
3. 预取在真实 loop 中由 `LoopPromptWaterfall`（输入落库前）启动后台任务，在 `AttachmentCollectEvent` 的 `TurnStart`/`TurnEnd` 收集点仅非阻塞消费已就绪结果；同时兼容 `UserPromptSubmit` 收集阶段携带的 prompt。未就绪时本轮跳过，不阻塞轮次。
4. 设计中的 `api-server` 路由在当前仓库归属 `HttpServerService` + `HttpRegistrar`，OpenAPI 操作已存在于 `core-openapi::v2::memory`；插件使用 `registrar.register` 注册 `/api/v2/memory/files` GET/DELETE，并导出 `HTTP_ROUTES` 的 503 声明。

## 决策

### D1 契约统一放在本地 `context-management-contracts::memory`

- `MemoryError` 为 `Io(IoError)`、`PathForbidden`、`LockFailed`、`ScanTimeout`、`DirUnavailable`、`IndexUnavailable`、`StatsUnavailable`、`Internal`，实现 `Display`/`Error`/`Serialize`/`Clone`。
- `MemoryIndex` trait 保留 `find_relevant(&self, query, memory_dir, opts) -> Result<Vec<RelevantMemory>, MemoryError>`。
- `MemoryIndexService`（`codeagent.memory.index`）提供 `MemoryIndexApi`：注册/注销实现、分发给实现；无实现或取消时返回空数组。
- `MemoryStatsService`（`codeagent.memory.stats`）提供 `MemoryStatsApi`：`degrade_memory_stat`、`read_memory_stats`、`remove_memory_stat`、`cleanup_orphaned_stats`、`merge_archived_stats`、`flush_all_buffers`。
- `MemoryWorkspaceService`（`codeagent.memory.workspace`）提供 `MemoryWorkspaceApi`：`list_memory_files`、`get_memory_file`、`delete_memory_file`、`is_memory_file`、`build_memory_prompt`、`scan_memory_files` 以及配置/检测辅助方法。
- 事件定义为本地 Cordis `Event`：`memory-management/memory.write`、`memory-management/memory.delete`、`memory-management/memory.recall`、`memory-management/memory.search.first_recall`，payload 字段严格按设计。

### D2 memory-index 零业务依赖

契约插件只依赖本地契约、SDK 和目录描述符，发布 `MemoryIndexService`。注册表用互斥保护单一活动实现；重复注册不同实现返回 `Internal`；缺失实现时 `find_relevant` 返回 `Ok(vec![])`。

### D3 FTS5 索引物理与查询

- 每记忆目录 `<memoryDir>/_memory_index.sqlite` 一库一连接，连接缓存在进程级 `HashMap`，以 `Mutex`/`RwLock` 保护。
- 表结构：
  - `memory_index` FTS5 虚表列：`description`、`content`（索引前文本 token 化）、`filename UNINDEXED`、`type UNINDEXED`、`layer UNINDEXED`、`filepath UNINDEXED`、`original_description UNINDEXED`。
  - `memory_vocab` 使用 `fts5vocab('memory_index', 'row')`。
  - `memory_file_mtime(filename TEXT PRIMARY KEY, mtime_ms REAL NOT NULL)` 旁表。
- 旧 schema 判定：`memory_index` 缺少 `content` 或 `layer` 列即视为旧 schema，DROP 后重建。
- 索引侧分词：ASCII 字母数字词小写且长度 >1；连续 CJK 字符生成相邻二字滑窗 bigram。查询侧先移除疑问词（为什么/什么/怎么/哪些/吗/呢），同样分词后过滤中文 26 虚词与英文 46 停用词。
- 三层过滤：P1 移除疑问词；P0 读取 `memory_vocab` 计算 `df/N`，`N>=10` 时丢弃 `df/N>0.3` 的词；P2 ASCII 词覆盖权重 2.0、CJK bigram 1.0，命中权重 <2.0 或相对最高分 `scoreRatio<0.1` 丢弃。
- 检索混合 BM25（FTS5 `bm25()` 取反）与加权覆盖分；最多返回 5 条；`already_surfaced` 在代码侧过滤；`exclude_types` 支持 `persistent`（排除 `layer=persistent` 与无 layer 的 user/feedback）及具体 type；查询 token 全量参数绑定并安全转义，防注入。
- 增量对账：目录变化后扫描 `.md`（排除 MEMORY.md、`.archive`、隐藏、非 md、type=experience），按文件 mtime 旁表跳过未变文件，只读取新增/变更文件并增删改条目；扫描预算 2000ms，超时返回 `ScanTimeout` 且不做破坏性删除。Unix 上目录 mtime 未变时直接返回；Windows NTFS 的目录 mtime 在新增/删除文件后不保证同步更新，因此仍列出目录项但由文件 mtime 旁表避免文件读取与重索引。
- 自愈：索引缺失/损坏/旧 schema 时重建，当轮返回空（`Ok(vec![])`）；重建用进行中集合防循环。`force_rebuild` 关闭连接、删整库文件、失效目录 mtime 后重建；普通 `rebuild` 仅 DROP 表保留库文件。
- 事件：订阅 `memory-management/memory.write` 做即时 insert（跳过 experience）；订阅 `memory-management/memory.delete` 即时 delete 并删旁表；事件失败只记 warn，不阻断发射方。

### D4 memory-stats 缓冲与文件锁

- `_recallStats.json` 为 `filename -> MemoryStatEntry` JSON 映射；serde 兼容设计 snake_case 字段并接受 camelCase alias，`low_quality_hit_count` 序列化为 `lowQualityHitCount`。
- `FLUSH_INTERVAL_MS=30000` 默认 30s；配置 `MemoryStatsConfig.flush_interval` 可供测试注入。写入先进缓冲；定时器到期 flush；flush 进行中到达的新写置 `pending_flush`，本轮结束立即补刷。
- flush 读写文件：文件不存在时先以 `create_new(true)` 写 `{}`（EEXIST 静默），再合并缓冲并按目录锁/原子临时文件替换写回；坏 JSON 的 flush 按空统计重写。退出时 defer 调 `flush_all_buffers`。
- `degrade_memory_stat`、`remove_memory_stat`、`cleanup_orphaned_stats`、`merge_archived_stats` 在目录级文件锁（重试 3 次）内读改写并直接落盘；`degrade` 不进缓冲。
- `read_memory_stats` 读盘；不存在/坏 JSON 返回 `StatsUnavailable`，调用方按空映射。`remove_memory_stat` 先清缓冲再清盘。`cleanup` 无变更不写盘。`merge_archived_stats` 将 `.archived/<category>/` 路径键的统计归并到主题文件名并合并计数/时间。
- 订阅 `memory-management/memory.recall` 自计数（排除 MEMORY.md 与非 md）；订阅 `memory-management/memory.delete` 清统计；订阅 `memory-management/memory.write` 清理孤儿与归档归并。`log_memory_recall_shape` 计算 `RecallShape`。

### D5 memory-workspace 路径与发现

- 根路径：`config_dir = <home>/.cac`；`memory_base = CODEAGENT3_REMOTE_MEMORY_DIR` 或 `config_dir`；`auto_mem_dir` 优先级：`CODEAGENT3_MEMORY_DIR_OVERRIDE`（不展开 `~`）→ settings `autoMemoryDirectory`（展开 `~`）→ `<memory_base>/projects/<sanitized canonical git root>/memory/`。
- 开关链：`CODEAGENT3_DISABLE_AUTO_MEMORY` → `CODEAGENT3_SIMPLE` → `CODEAGENT3_REMOTE` 且无 `CODEAGENT3_REMOTE_MEMORY_DIR` → settings `autoMemoryEnabled` → 默认 true。`memory_layer_filter` 经 `FeatureFlagSdk` 读取，缺省 true。
- 7 阶段发现按优先级：Managed（`<memory_base>/managed/AGENTS.md` 与 `rules/*.md`）、User（`<config_dir>/AGENTS.md` 与 `rules/*.md`，受 userSettings 门控）、Additional（`CODEAGENT3_ADDITIONAL_ASSETS_DIR`，受 additionalSettings 门控）、Project+Local（从请求目录向上走查 `AGENTS.md`/`AGENTS.local.md`/`.cac/rules/*.md`，嵌套 worktree 跳过 canonical root 到 worktree root 间 Project 层）、Additional Directories（`--add-dir` 列表 + `CODEAGENT3_ADDITIONAL_DIRECTORIES_AGENTS_MD` 门控）、AutoMem（`MEMORY.md` + 深度 ≤3 递归主题文件）、AgentMemory（project + user 作用域 agentType 目录 `.md`）。
- 条件规则 `paths` globs 存在时用独立 `conditional_paths` 集合二次扫描，`includeConditional` 缺省按面板固定 true。`@include external` 默认不展开，User 层恒允许；展开失败或未审批跳过并保留其余文件。
- 文件读取只解析前 30 行 frontmatter，mtime 降序、maxFiles=150 截断；扫描超时预算 2000ms，`MemoryScanResult.timed_out` 区分超时与真空目录；统计补充失败按空映射。

### D6 memory-workspace 截断、校验、提示词与写入门控

- `truncate_entrypoint_content`：超 200 行先截前 200 行；再对结果按 25000 字节在最后一个完整换行处截断；截断时追加 WARNING（单行建议 ≤200 字符）。返回 `EntrypointTruncation` 计数与两个截断标志。
- `validate_memory_index`：只匹配指针行 `- [title](target)`；跳过 URL 与非 `.md`；相对目标以 memory dir 解析；全部有效返回 0 不写盘；有悬空指针才写回清理后的 MEMORY.md。
- `build_memory_prompt`：读取（不建目录）`MEMORY.md`，空/失败给 "currently empty..." 占位；包含五类分类法行为指令与 "What NOT to save" 门控；截断后拼 `## MEMORY.md` 章节；记录目录计数遥测但不触发淘汰（eliminate 后续阶段自查）。
- `create_auto_mem_can_use_tool`：Read/Grep/Glob 放行；Bash 仅放行只读命令白名单，Windows 拦截 `head`/`tail` 并提示用 Read offset/limit；Edit/Write 仅允许 lexical normalize 后位于 autoMemDir 内；其他拒绝，拒绝文案按设计。
- `is_memory_file`、`is_auto_managed_memory_pattern`、`is_memory_directory`、`is_shell_command_targeting_memory` 按 AR-MEM-MD01–05 实现，路径先 normalize 防 `..` 绕过。
- 删除白名单独立函数 `is_deletable_memory_path`：仅 AutoMem、AgentMemory project、AgentMemory user；AgentMemory local、REMOTE 挂载点、Managed/User/Project/Local 拒绝。

### D7 每轮召回预取与附件注入

- `WorkspaceRecall` 维护每会话 surfaced 路径集合、累计字节、prefetch 句柄（oneshot + 取消令牌 + settled 代次）。
- 门控：自动记忆开关 + layer filter → 输入长度（CJK 字符 ≥2 或 ASCII 连续字符 ≥3）→ 会话累计 <61440 字节 → 非阻塞 spawn 预取。取消令牌传入检索或在结果取消时丢弃。
- 预取任务调用 `MemoryIndexService.find_relevant`，传入 `already_surfaced`、`query_chain_id`、`exclude_types`（layer filter 为 true 时含 `persistent`），过滤 experience 与 persistent 兜底，最多 5 条。
- desc-only 行格式 `- [description](filePath)`，无描述退化 `- filePath`；字符预算 6400 按相关性累加，超预算即停止；构造异常时记录路径并生成空占位。
- 消费时按当前 surfaced/readFileState（消息中 ToolUse 的 file_path/path）二次过滤，累计会话字节不超过 61440；命中发射 `memory-management/memory.recall`。首次召回且存在 `contextfs/memories/` 无 `.migrated-to-legacy` 标记时发射一次 `memory-management/memory.search.first_recall`。
- 生成 `nested_memory` 收集项：读取已选文件引用的相对/绝对 `.md`（markdown 链接或 `@include`），未 surfaced 且未超预算时追加附件。
- 经 `ContextAttachmentsService` 注册 `relevant_memories` 与 `nested_memory` 序列化器；`AttachmentCollectEvent` mapper 在 TurnStart/TurnEnd 追加就绪结果。

### D8 HTTP 端点

- `GET /api/v2/memory/files`：校验 principal 存在（无则 401）；`directory` 缺失/空/非法或不存在返回 400/404；`limit>500` 或 `<=0`、`offset<0` 返回 400；调用 workspace 分页并映射为 `core_wire::responses::memory::MemoryFileArray`（7 值 type、mtimeMs、recallCount）；`limit` 缺省响应为 null。
- `DELETE /api/v2/memory/files`：校验 principal；body `MemoryFileDelete.path`；白名单外返回 403，目标不存在 404，成功返回 `{ok:true,path}`；删除后发 `memory-management/memory.delete` 事件并同步调用 stats 清理。
- 导出 `HTTP_ROUTES` 两个 `DeclaredRoute`；OpenAPI 复用 `core-openapi::v2::memory` 已有操作，避免重复声明。

### D9 装配与旧链路处理

- `contracts/core-plugins.json` 保持单一 `memory_management` 条目（directory `crates/core/plugins/context-management/memory-management`，package `codeagent-plugin-memory-management`，domain `context-management`）；`core-plugin-catalog` 只生成该单一逻辑插件描述符，不登记四个/13 个 plugin_id。
- Cargo workspace 只保留单一 `crates/core/plugins/context-management/memory-management` member（不再有 13 个 memory-* crate member）；bootstrap 从 `codeagent_plugin_memory_management` 引入并挂载四组件，在上下文段之后按 `memory-index → memory-index-fts5 → memory-stats → memory-workspace` 顺序挂载，并在 default_plan 声明对应服务/插件条目，保证声明顺序与首次 Active 顺序一致且无晚发布重启。
- 旧 `memory-management` crate 整个删除，同时清理其 workspace 成员、插件清单、产品定义、产品目录、bootstrap/CLI/apps/server 依赖、旧 `MemoryService`/`MemoryRetrieval`/`SqliteMemoryPlugin`/`MemoryCandidate`/`memory_ranker`/WASI/Worker 记忆排序链路及对应测试。默认装配与 `default_plan.rs` 只保留单一 `memory_management` crate 的四个记忆组件；会话管理自身的 SQLite 记忆存储实现（`session-management` 内存存储与历史表结构）与本任务无关，保持原状。
- HTTP 声明路由：`codeagent_plugin_memory_management::memory_workspace::HTTP_ROUTES` 接入 bootstrap-runtime `declared_http_routes(maintenance)`（普通与维护模式均声明，维护模式保持 503 兜底语义）；删除仅测试使用的 `MemoryWorkspaceHttpPlugin`，由 `memory_management::workspace` 的 `MemoryWorkspacePlugin` 统一在可选 `HttpServerService` 存在时注册，避免重复注册和死代码。
- 预取生命周期（AR-WS-RP02）：`finish_turn` 不再取消未就绪预取，句柄保留到下轮收集点继续可消费；仅在会话关闭（`reset_session`）、显式取消（`cancel_pending_prefetch`）或新查询替换时取消清理。
- 设置来源门控与合并：`settings::read_workspace` 通过 `SettingsProvider::bind_workspace` + `read_config(None)` 读取多来源合并后的 effective 文档，并按 `LayerStatus::Disabled` 映射 `userSettings`/`additionalSettings`/`projectSettings`/`localSettings` 四个来源门控到七个发现阶段；绑定失败时回退 `read_user`。
- 设置按请求目录隔离：移除插件挂载时的进程 `current_dir` 解析；HTTP handler 与预取监听起点等异步边界按请求/会话目录调用 `MemoryWorkspace::resolve_directory_settings`，以规范化目录为键缓存该目录的 settings/additionalDirectories 快照。每次请求边界覆盖对应目录条目（不跨目录串用），同步 API 按目录读取缓存快照并在缺失时回退基础配置；提供 `invalidate_directory_settings`/`clear_directory_settings_cache` 显式失效。
- 服务槽完整转发：`MemoryWorkspaceService` 完整转发 `MemoryWorkspaceApi` 的 8 个公开方法（补齐 `scan_memory_files`/`resolve_memory_dir`/`can_use_tool`）；`MemoryStatsService` 补齐 `cleanup_orphaned_stats`/`merge_archived_stats`/`log_memory_recall_shape`；`MemoryIndexService` 原有 3 个方法已完整，均补转发测试。
- 外部阻塞 TODO（需在后续跨域/外部契约阶段解除，当前均 fail-soft）：
  - `TODO(memory-external: ...)`（`memory-management/src/memory_workspace/detect.rs`）：工具域 `tool-fs`/`tool-fs-search`/`tool-shell` 尚未接入 `is_memory_file`/memory_detection 消费点（AR-MEM-MD01..AR-MEM-MD05）；当前由 `memory-workspace` 暴露检测 API，解除需工具域插件接线。
  - `TODO(memory-external: ...)`（`memory-management/src/memory_workspace/discover.rs`）：AR-WS-FP05 要求按请求目录 `getCurrentProjectConfig(directory)` 查询 `@include external` 审批，当前契约无该审批字段；当前使用 fail-closed 的 `include_external` 布尔（默认 false，User 层恒允许），解除需配置/权限契约提供按请求目录的审批查询。

## 文件结构

| 文件/目录 | 作用 | 依据 |
|---|---|---|
| `crates/core/contracts/context-management-contracts/src/memory/` | memory 类型、事件、服务槽、接口 trait | 主设计 3.1.6.5/3.1.6.6 |
| `crates/core/plugins/context-management/memory-management/src/memory_index/` | 契约服务与注册表 | 3.1.6.3/3.1.6.6 memory-index |
| `crates/core/plugins/context-management/memory-management/src/memory_index_fts5/` | FTS5 实现、分词、过滤、对账、事件同步 | AR-FTS-R01–R10 |
| `crates/core/plugins/context-management/memory-management/src/memory_stats/` | `_recallStats.json`、缓冲、锁、事件计数 | AR-STAT-B01–B09 |
| `crates/core/plugins/context-management/memory-management/src/memory_workspace/` | 发现/扫描/截断/校验/提示词/写入门控/召回/附件/HTTP | AR-WS-*、AR-MEM-* |
| `contracts/core-plugins.json`、`core-plugin-catalog` | 插件清单与生成目录 | 门禁 |
| `crates/core/bootstrap-plan/src/default_plan.rs`、`crates/core/bootstrap-runtime/src/service/runtime_plugins.rs` | 四组件装配与旧链路清理 | 启动顺序门禁/全目标编译/边界检查 |

## Test Design

| 用例 | 期望值（字面量锁定） | 来源 |
|---|---|---|
| 事件名与 payload serde | `"memory-management/memory.write"` / `"memory-management/memory.delete"` / `"memory-management/memory.recall"` / `"memory-management/memory.search.first_recall"`，字段齐全 | 主设计 3.1.6.9 |
| 无实现/取消时 find_relevant | `Ok(vec![])` | 主设计 memory-index 契约 |
| 分词 | `"Rust内存"` → 索引含 `rust`、`内存`、`存内`? 以相邻 bigram `内存` 为准；查询停用词移除后只剩实词 | AR-FTS-R05 |
| P1/P0/P2 | 疑问词/高频词/低覆盖候选被过滤，MIN_HIT_WEIGHT=2.0，scoreRatio<0.1 丢弃 | AR-FTS-R02–R04 |
| 旧 schema/缺失重建 | 旧表无 `layer` 列被 DROP 重建；首次查询返回空，第二次命中 | AR-FTS-R06/R07 |
| experience 跳过 | `type: experience` 文件不写入 FTS5 三路径 | AR-FTS-R08 |
| 对账超时/未变 | 目录 mtime 未变不扫描；超时不清空索引 | AR-FTS-R01/AR-MEM-SC04 |
| 事件同步 | 写入后索引即时命中；删除后不再命中且旁表无记录 | AR-FTS-R10/R09 |
| 统计刷写/降级/清理/归档 | recall=1，degrade 后 recall=0、low_quality=1、negative 时间>0；删除后条目消失；孤儿清理/归档合并计数正确 | AR-STAT-B01–B09 |
| 7 阶段发现与分页 | 各层 type 与路径正确；limit=500 上限、offset 越界空页、total/hasMore 正确 | AR-WS-FP01–FP05 |
| 截断/校验 | 201 行截为 200 行 + warning；>25000 字节按最后换行截断；无悬空不写回 | AR-MEM-ET01–04、AR-MEM-IV01–03 |
| 写入白名单/路径遍历 | 自动记忆目录内 allow；`../` 越界 deny；Windows head/tail deny；managed/local/remote delete 403 | AR-WS-AW01–03、AR-WS-FP03 |
| 召回/预算/去重 | 最多 5 条；desc 行预算 6400 停止；会话累计 61440；已 surfaced/已读过滤；首次召回只发一次 | AR-WS-RP01–07、AR-WS-DB01–05 |
| HTTP | GET 200 形状含 7 值 type、recallCount、limit null；limit>500 400；DELETE 白名单外 403、缺失 404、成功 200 并触发事件 | 3.1.6.6 对外 API |
| 启动顺序 | default_plan 声明顺序与首次 Active 顺序一致且无重启 | 既有门禁 |

## 验证

`cargo fmt --all -- --check`、单一 crate `cargo test`、`cargo check --workspace --all-targets --locked`、单一 crate/受影响目标 clippy、`python -B scripts/check_plugin_boundaries.py`、`python -B scripts/check_test_layout.py`、`python -B scripts/generate_core_plugin_catalog.py --check`、`openspec validate memory-phase1-quick --strict`、bot-gate/rb-verify。
