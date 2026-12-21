## ADDED Requirements

### Requirement: memory-index 契约与实现注册

`context-management-contracts::memory` SHALL 定义 `MemoryIndex::find_relevant(query, memory_dir, opts) -> Result<Vec<RelevantMemory>, MemoryError>`、`RelevantMemory`、`FindRelevantMemoriesOptions`（取消信号、`already_surfaced`、`query_chain_id`、`exclude_types`）、统一 `MemoryError` fail-soft 语义，以及 `memory-management/memory.write`/`memory-management/memory.delete` 事件语义。`memory_management` crate 的 `memory_index` 子模块 SHALL 发布 `codeagent.memory.index` 服务并允许实现通过 `register_index` 注册；没有实现或取消时 SHALL 返回空数组，重复注册不同实现 SHALL 返回 `Internal`。

#### Scenario: 无实现时降级为空
- **WHEN** 调用 `find_relevant` 且尚未注册任何实现
- **THEN** 返回 `Ok(vec![])`，不报错

#### Scenario: 注册实现后分派
- **WHEN** 注册一个返回固定命中的实现并调用 `find_relevant`
- **THEN** 返回该实现的命中结果

#### Scenario: 取消信号生效
- **WHEN** 查询的取消令牌已取消
- **THEN** 返回空结果

### Requirement: FTS5 索引结构、分词与三层过滤

`memory-index-fts5` SHALL 为每个记忆目录建立 `<memoryDir>/_memory_index.sqlite`，包含 `memory_index` FTS5 虚表（`description`/`content` 全文列与 `filename`/`type`/`layer`/`filepath`/`original_description` 的 UNINDEXED 列）、`memory_vocab` row 虚表与 `memory_file_mtime` 旁表；旧 schema（缺 `content` 或 `layer` 列）SHALL DROP 重建。索引侧 SHALL 分词为 ASCII 小写词（长度>1）与 CJK 二字滑窗；查询侧 SHALL 额外移除疑问词并过滤中文 26 虚词与英文 46 停用词。检索 SHALL 依次执行 P1 疑问词移除、P0 动态 IDF（N>=10 时丢弃 df/N>0.3）、P2 加权覆盖（ASCII 2.0、CJK bigram 1.0、MIN_HIT_WEIGHT=2.0、scoreRatio<0.1 丢弃），并混合 BM25 与加权覆盖评分，最多返回 5 条。

#### Scenario: 中英文混合检索
- **WHEN** 索引包含描述 “Rust 内存管理” 的文件并以中文/英文查询
- **THEN** 该文件被召回且描述沿用原始 description

#### Scenario: 停用词与高频词被过滤
- **WHEN** 查询仅由停用词或疑问词组成，或语料 >=10 篇且某词 df/N>0.3
- **THEN** 不产生命中结果

#### Scenario: 低覆盖候选被丢弃
- **WHEN** 某候选的命中权重低于 2.0 或相对最高分 scoreRatio<0.1
- **THEN** 该候选不出现在结果中

#### Scenario: experience 类型不进入索引
- **WHEN** 文件 frontmatter `type: experience`
- **THEN** insert、reconcile、rebuild 三条路径均不写入 FTS5 索引

### Requirement: FTS5 对账、重建、自愈与事件同步

`memory-index-fts5` SHALL 在每次 `find_relevant` 前执行增量对账：目录 mtime 可靠且未变时零开销；否则按 `memory_file_mtime` 旁表跳过未变文件，仅读取并处理新增/删除/变更条目（Windows 目录 mtime 不保证同步更新时仍列目录以发现变化）；扫描受 2000ms 预算约束，超时 SHALL 返回 `ScanTimeout`/空结果且不得执行破坏性删除。索引缺失/损坏/旧 schema SHALL 触发重建并在当轮返回空；重建进行中 SHALL 防循环；`force_rebuild` 额外删除整个库文件并失效目录 mtime 缓存。插件 SHALL 订阅 `memory-management/memory.write` 即时 insert（跳过 experience）与 `memory-management/memory.delete` 即时 delete 并清理旁表。

#### Scenario: 首次查询自愈
- **WHEN** 索引文件不存在且目录有可索引文件，第一次调用 `find_relevant`
- **THEN** 建立索引并返回空数组；下一次查询可召回

#### Scenario: 目录未变跳过对账
- **WHEN** 平台目录 mtime 未变化且再次调用 `find_relevant`
- **THEN** 不重新读取记忆文件内容，直接查询现有索引

#### Scenario: 删除事件联动清理
- **WHEN** 发送 `memory-management/memory.delete {memory_dir, filename, reason}`
- **THEN** 索引条目与 `memory_file_mtime` 旁表条目均被删除

#### Scenario: 重建进行中防循环
- **WHEN** 同一目录重建尚未完成时再次触发查询
- **THEN** 不会再启动嵌套重建，返回空结果

### Requirement: memory-stats 公共使用记录

`memory-stats` SHALL 读写 `<memoryDir>/_recallStats.json` 的 `MemoryStatEntry` 映射，订阅 `memory-management/memory.recall` 自计数并缓冲，默认 30s 刷写；刷写期间新写置 `pendingFlush` 后立即补刷；文件不存在时以 `create_new` 写 `{}` 并忽略 EEXIST；退出前调用清理回调刷写全部缓冲。降级、删除清理、孤儿清理、归档归并 SHALL 在文件锁（重试 3 次）内读改写直接落盘；`read_memory_stats` 在文件不存在或 JSON 无效时返回 `Err`，调用方按空映射继续。

#### Scenario: 召回计数缓冲后落盘
- **WHEN** 订阅收到 `memory-management/memory.recall` 并触发 flush
- **THEN** `_recallStats.json` 中该文件 `recall_count` 增加 1 且 `last_accessed_at_ms` 更新

#### Scenario: 负面反馈降级
- **WHEN** 调用 `degrade_memory_stat(dir, file, NegativeFeedback)`
- **THEN** `recall_count` 减 1（下限 0）、`low_quality_recall_count` 加 1、`last_negative_feedback_at_ms` 更新，并直接落盘

#### Scenario: 删除与孤儿清理
- **WHEN** 调用 `remove_memory_stat` 或 `cleanup_orphaned_stats`
- **THEN** 缓冲与文件中对应条目被移除；无变更时 cleanup 不写盘

#### Scenario: 归档归并
- **WHEN** 统计中存在 `.archived/<category>/<file>` 键
- **THEN** 其计数与时间归并到 `<file>` 主条目并从原键移除

### Requirement: 工作目录记忆发现与扫描

`memory-workspace` SHALL 执行 7 阶段发现（Managed → User → Additional → Project+Local → Additional Directories → AutoMem → AgentMemory），受环境变量与配置门控，条件规则使用独立去重集合二次扫描，分页 `limit<=500`/`offset` 缺省 0/`limit` 缺省为 null。递归扫描 SHALL 只纳入 `.md`，排除 `MEMORY.md`、`.archive`、隐藏文件、非 md；只读前 30 行 frontmatter，按 mtime 降序、maxFiles=150 截断，2000ms 超时返回 `timed_out=true` 与空清单，部分失败降级为可读文件。文件列表 SHALL 经 memory-stats 补充 `recallCount`，Err 时按 0。

#### Scenario: 发现层级与分页
- **WHEN** 请求目录下各层存在记忆文件并调用列表
- **THEN** 返回按层优先级排列的文件、正确 type 七枚举值、total/offset/limit/hasMore；offset 超总数返回空页且保留 total

#### Scenario: 扫描超时与真空目录区分
- **WHEN** 扫描预算耗尽或目录为空
- **THEN** 超时返回 `timed_out=true`，空目录返回 `timed_out=false`

#### Scenario: 悬空指针校验
- **WHEN** `MEMORY.md` 指针目标全部存在
- **THEN** 返回移除数 0 且不写盘

#### Scenario: 悬空指针清理
- **WHEN** `MEMORY.md` 存在指向已删除 `.md` 的指针行
- **THEN** 移除该行并写回，返回移除数

### Requirement: MEMORY.md 截断、提示词与写入门控

`memory-workspace` SHALL 实现 MEMORY.md 双层截断（先 200 行，再按 25000 字节在最后完整换行处截断，附 WARNING）、`build_memory_prompt`（五类分类法与 What NOT to save 门控、空入口占位、只读不建目录）、`create_auto_mem_can_use_tool`（Read/Grep/Glob 放行、只读 Bash 白名单、Windows 拦截 head/tail、Edit/Write 仅限 autoMemDir 归一化路径内）、`is_memory_file` 与 shell/pattern/directory 检测，以及删除白名单 `is_deletable_memory_path`（仅 AutoMem/AgentMemory project/AgentMemory user）。

#### Scenario: 双层截断
- **WHEN** 输入超过 200 行或超过 25000 字节
- **THEN** 返回截断内容、正确 line_count/byte_count 与 was_line_truncated/was_byte_truncated，并包含 WARNING

#### Scenario: 写入门控路径遍历
- **WHEN** Edit/Write 目标路径经 normalize 后位于 autoMemDir 外（含 `../` 绕过）
- **THEN** 拒绝并返回设计中的 deny 文案

#### Scenario: Windows head/tail 拦截
- **WHEN** 在 Windows 上 Bash 调用 head/tail
- **THEN** 拒绝并提示使用 Read offset/limit

#### Scenario: 删除白名单
- **WHEN** 路径位于 AgentMemory local 或 REMOTE 挂载点或 Managed/User/Project/Local
- **THEN** 判定为不可删（HTTP 403）

### Requirement: 每轮召回预取、desc-only 注入与附件

`memory-workspace` SHALL 通过 `MemoryIndexService` 契约执行召回，在 `LoopPromptWaterfall` 输入提交时启动非阻塞预取，并在 `AttachmentCollectEvent` 的 TurnStart/TurnEnd 收集点只消费已就绪结果，未就绪跳过。预取 SHALL 检查自动记忆开关与 layer filter、输入长度（CJK>=2 或 ASCII>=3）、会话累计 61440 字节；结果最多 5 条，desc-only 行格式 `- [description](filePath)`（无描述 `- filePath`）且字符预算 6400 超即停；过滤已 surfaced/readFileState/experience/persistent；生成 `nested_memory` 附件；注册 `relevant_memories` 与 `nested_memory` 序列化器；命中发 `memory-management/memory.recall`，首次召回发一次 `memory-management/memory.search.first_recall`；取消令牌传递并丢弃取消结果。

#### Scenario: 未就绪不阻塞
- **WHEN** 预取尚未完成时触发 TurnStart 收集
- **THEN** 本轮不追加相关记忆附件且收集立即继续

#### Scenario: 就绪后消费并去重
- **WHEN** 预取完成并在后续收集点消费
- **THEN** 追加 desc-only 附件、累计会话字节、标记已表面路径并发 `memory-management/memory.recall`；同一路径下一轮不再注入

#### Scenario: 每轮与字符预算
- **WHEN** 检索命中超过 5 条或描述行累计超过 6400 字符
- **THEN** 只注入前 5 条且超预算处停止累加

#### Scenario: 首次召回事件一次
- **WHEN** 存在 `contextfs/memories/` 且无 `.migrated-to-legacy` 时首次召回
- **THEN** 发射一次 `memory-management/memory.search.first_recall`，后续召回不再发射

### Requirement: 记忆文件管理 HTTP 端点

`memory-workspace` SHALL 注册 `GET /api/v2/memory/files` 与 `DELETE /api/v2/memory/files`，导出对应 `HTTP_ROUTES` 503 声明；两个端点 SHALL 要求认证 principal。GET SHALL 按 OpenAPI `memory.files` 返回 `MemoryFileArray`（7 值 type、mtimeMs、recallCount），非法/缺失参数返回 400、不存在目录返回 404、limit>500 或 <=0、offset<0 返回 400。DELETE SHALL 解析 `MemoryFileDelete.path`，白名单外或 Managed 返回 403，文件不存在返回 404，成功返回 `{ok:true,path}`，删除后发射 `memory-management/memory.delete` 并清理统计。

#### Scenario: 列表分页与响应形状
- **WHEN** 请求 `GET /api/v2/memory/files?directory=<dir>&limit=1&offset=0`
- **THEN** 返回 200 与 `{files,total,offset,limit,hasMore}`，type 为契约枚举值，未给 limit 时 `limit:null`

#### Scenario: 非法参数
- **WHEN** `limit=501`、`offset=-1` 或缺少合法 `directory`
- **THEN** 返回 400，不进入发现流程

#### Scenario: 删除越权与不存在
- **WHEN** DELETE 目标在白名单外，或文件不存在
- **THEN** 分别返回 403 / 404，白名单外无磁盘副作用

#### Scenario: 删除成功联动
- **WHEN** DELETE 删除 AutoMem 或 AgentMemory project/user 文件
- **THEN** 返回 200 `{ok:true,path}`，文件被删除，发射 `memory-management/memory.delete` 且统计条目被清理

### Requirement: 插件装配、清单与旧挂载处理

单一 `memory_management` 逻辑插件 SHALL 在 `contracts/core-plugins.json` 仅保留一个条目（directory `crates/core/plugins/context-management/memory-management`、package `codeagent-plugin-memory-management`），生成 `core-plugin-catalog`，Cargo workspace 仅保留单一 `memory-management` member，并由 bootstrap 从 `codeagent_plugin_memory_management` 挂载四组件；装配顺序 SHALL 为 memory-index → memory-index-fts5 → memory-stats → memory-workspace，并与 default_plan 声明顺序一致、无晚发布重启。旧 `memory-management` 目录及其 `MemoryService`/`MemoryRetrieval`/`SqliteMemoryPlugin`/`MemoryCandidate`/`memory_ranker` 与 WASI/Worker 记忆排序链路 SHALL 从仓库、清单、产品定义、依赖、装配与测试中彻底删除，不得保留悬空引用。

#### Scenario: 目录与边界门禁
- **WHEN** 运行插件边界、测试布局、目录生成检查
- **THEN** 全部通过，单一 crate 目录/元数据/描述符与四个子模块结构符合仓库约定

#### Scenario: 默认启动无重启
- **WHEN** 运行 bootstrap 默认装配顺序与启动测试
- **THEN** 新服务按声明顺序首次 Active 且无依赖晚发布导致的重启
