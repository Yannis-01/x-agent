# 记忆管理第一阶段四组件（单一 memory_management crate）实施任务

## 1. 契约与 memory-index 子模块

- [x] 1.1 Write tests：在 `context-management-contracts/tests/memory_contracts.rs` 与 `memory-management/tests/plugin/memory_index.rs` 覆盖类型 serde、事件名/payload、无实现降级、注册分发、取消信号、重复注册拒绝与工厂归属，确认 RED。
- [x] 1.2 Implement：在 `context-management-contracts/src/memory/` 落地类型、错误、事件、`MemoryIndex`/`MemoryStats`/`MemoryWorkspace` 契约与服务槽；在单一 `memory-management` crate（package `codeagent-plugin-memory-management`，logical plugin `memory_management`）内新增 `memory_index` 子模块（注册表、共享顶层 descriptor/plugin/factory），并补唯一 Cargo workspace/member。
- [x] 1.3 Verify：运行契约与 memory-index 测试、fmt/clippy 局部检查，确认 GREEN 并提交。

## 2. memory-index-fts5 子模块

- [x] 2.1 Write tests：在 `memory-management/tests/`（`memory_index_fts5_index`） 覆盖建库/DDL/旧 schema 重建、中英文分词与停用词、P1/P0/P2 过滤、BM25+覆盖排序、limit 5、already_surfaced/exclude_types、experience 跳过、目录/file mtime 对账、超时不破坏、forceRebuild、事件即时 insert/delete/旁表清理、插件注册与工厂归属，确认 RED。
- [x] 2.2 Implement：实现 `memory_management` crate 的 `memory_index_fts5` 子模块（连接缓存、分词、查询过滤、对账/重建/自愈、事件订阅、启动注册、fs 依赖注入与适配入口）。
- [x] 2.3 Verify：运行 FTS5 测试、fmt/clippy 局部检查，确认 GREEN 并提交。

## 3. memory-stats 公共使用记录子模块

- [x] 3.1 Write tests：在 `memory-management/tests/`（`memory_stats`） 覆盖 `_recallStats.json` 读写/兼容字段、事件订阅缓冲、定时与手动 flush、pendingFlush、wx 创建、坏 JSON 降级、degrade/remove/cleanup/merge_archived、文件锁并发、RecallShape 与插件生命周期，确认 RED。
- [x] 3.2 Implement：实现 `memory_management` crate 的 `memory_stats` 子模块（缓冲刷写、锁、文件操作、事件订阅、退出清理与适配入口），补配置注入项与统计遥测。
- [x] 3.3 Verify：运行 memory-stats 测试、fmt/clippy 局部检查，确认 GREEN 并提交。

## 4. memory-workspace 工作目录记忆子模块

- [x] 4.1 Write tests：在 `memory-management/tests/`（`memory_workspace*`） 覆盖 7 阶段发现/条件规则/分页/多目录隔离、扫描过滤/截断/超时/统计补充、MEMORY.md 双层截断/校验/提示词组装、写入白名单/路径归一化/Windows 拦截、is_memory_file/shell/pattern/directory 检测、删除白名单、召回门控/预算/去重/nested_memory/首次召回事件/附件序列化与收集、HTTP GET/DELETE 鉴权/参数/响应/事件，确认 RED。
- [x] 4.2 Implement：实现 `memory_management` crate 的 `memory_workspace` 业务模块与 Cordis 适配入口：路径与配置（env_access/settings/feature flags）、发现与扫描、截断校验提示词、写入门控与检测、召回预取与附件、HTTP 路由与 503 声明、服务发布。
- [x] 4.3 Verify：运行 workspace 测试、fmt/clippy 局部检查，确认 GREEN 并提交。

## 5. 清单、装配与旧挂载处理

- [x] 5.1 Implement：保持 `contracts/core-plugins.json` 单一 `memory_management` 条目（不登记四个/13 个 plugin_id），运行生成目录脚本；在 bootstrap 默认装配与 `default_plan.rs` 从 `codeagent_plugin_memory_management` 按依赖顺序接入四组件；删除旧 `memory-management` 目录并清理 `MemoryService`/`MemoryRetrieval`/`SqliteMemoryPlugin`/`MemoryCandidate`/`memory_ranker` 及 WASI/Worker 记忆排序链路在清单、产品定义、bootstrap/CLI/apps/server 依赖与测试中的全部引用。
- [x] 5.2 Verify：运行 `cargo check --workspace --all-targets --locked`、bootstrap 默认顺序/无重启测试与相关插件测试，提交。
- [x] 5.3 Verify：全仓搜索确认无旧插件 crate 目录/多个 catalog 条目、旧 `MemoryService`/`MemoryRetrieval`/`SqliteMemoryPlugin`/`MemoryCandidate`/`memory_ranker` 悬空引用；重新运行格式/编译/测试/边界/目录/目录生成与 openspec 校验。

## 6. 最终验证与清理审查

- [x] 6.1 Verify：`cargo fmt --all -- --check`、单一 crate `cargo test`、`cargo check --workspace --all-targets --locked`、clippy 新增/受影响目标无新增 warning。
- [x] 6.2 Verify：`python -B scripts/check_plugin_boundaries.py`、`python -B scripts/check_test_layout.py`、`python -B scripts/generate_core_plugin_catalog.py --check`、`openspec validate memory-phase1-quick --strict`。
- [x] 6.3 Verify：执行 rb-verify / bot-gate 或等价手动验证流水线并记录真实输出；检查并清理本任务临时产物（不提交 target/tmp 证据）。

## 7. 主会话检视修复

- [x] 7.1 接入 `memory-workspace::HTTP_ROUTES` 到 `serving.rs::declared_http_routes`（普通+维护模式），补充声明路由测试并移除仅测试使用的 `MemoryWorkspaceHttpPlugin` 避免重复注册。
- [x] 7.2 修正 AR-WS-RP02：`finish_turn` 保留未就绪预取句柄到下轮收集点，补充“首轮未就绪、下轮可消费”及显式/轮级取消回归测试。
- [x] 7.3 配置读取改为 `SettingsProvider::bind_workspace` + `read_config(None)` 多来源 effective 合并，并按 `LayerStatus::Disabled` 实现 User/Additional/Project/Local 四个来源门控，补充设置单元测试与发现门控测试。
- [x] 7.4 逐项核实外部阻塞并保留可搜索 TODO：工具域记忆检测消费者（AR-MEM-MD01..MD05，`detect.rs`）与 `@include external` 按请求目录审批（AR-WS-FP05，`discover.rs`）；设置来源合并与门控已使用当前契约实现，不保留 TODO。

## 8. 第二轮检视修复

- [x] 8.1 设置解析去进程级固化：移除插件 apply 时的 `std::env::current_dir()` 读取；HTTP handler 与预取监听起点按请求/会话 directory 调用 `resolve_directory_settings`，按规范化目录缓存并支持显式失效；补两个不同目录配置隔离（发现/门控与预取/HTTP）回归测试。
- [x] 8.2 服务槽完整转发：`MemoryWorkspaceService` 补齐 `scan_memory_files`/`resolve_memory_dir`/`can_use_tool`；`MemoryStatsService` 补齐 `cleanup_orphaned_stats`/`merge_archived_stats`/`log_memory_recall_shape`；核实 `MemoryIndexService` 无遗漏并补契约转发测试。
