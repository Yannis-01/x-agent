# 记忆管理第二阶段五组件（单一 memory_management crate）实施任务

## 1. 契约扩展与 memory_global 子模块

- [x] 1.1 Write tests：在 `context-management-contracts/tests/memory_phase2_contracts.rs` 与 `memory-management/tests/`（`memory_global`） 覆盖服务槽名称、类型/事件 serde、Managed/User 发现、损坏跳过、`@include` 展开、`agents_md` 段落、Managed 路径保护、提示词段落注册注销与工厂归属，确认 RED。
- [x] 1.2 Implement：扩展 `context-management-contracts::memory` 五组件类型/事件/服务槽；在已有 `memory-management` crate 内新增 `memory_global` 子模块（发现、解析、保护、env_access、settings 适配、`agents_md` 段落注册、服务发布）。
- [x] 1.3 Verify：运行契约与 memory-global 测试、fmt/clippy 局部检查，确认 GREEN 并提交。

## 2. memory_rules 与 workspace 条件规则协同

- [x] 2.1 Write tests：在 `memory-management/tests/`（`memory_rules`/`memory_workspace_conditional_rules`） 覆盖规则发现/frontmatter、glob 匹配（`**`/`*`/`?`/字符类/`{a,b}`/路径归一）、persistent 兜底、越界读取拒绝、元数据保留、可选 rules 服务条件附件注入与序列化，确认 RED。
- [x] 2.2 Implement：在单一 crate 内新增 `memory_rules` 子模块（规则发现、条件匹配、服务发布、插件适配）；扩展 `memory_workspace` 可选注入 `MemoryRulesService` 并在附件收集阶段注入/序列化条件规则。
- [x] 2.3 Verify：运行 memory-rules、memory-workspace 回归与 fmt/clippy 局部检查，确认 GREEN 并提交。

## 3. memory_agents 子模块

- [x] 3.1 Write tests：在 `memory-management/tests/`（`memory_agents`） 覆盖三作用域路径与 REMOTE local、冒号替换、路径遍历防护、入口/提示词/列表/读取/删除白名单、工具去重注入、系统提示词闭包、快照三态/初始化/并发仅 user、spawn 环境转发辅助、提示词章节注册，确认 RED。
- [x] 3.2 Implement：在单一 crate 内新增 `memory_agents` 子模块（路径解析、提示词、工具/提示词注入、快照管理、删除与事件、`agent_memory` 段落、teammate 继承辅助、服务发布）；记录外部接线 TODO。
- [x] 3.3 Verify：运行 memory-agents 测试与 fmt/clippy 局部检查，确认 GREEN 并提交。

## 4. memory_experience 子模块

- [x] 4.1 Write tests：在 `memory-management/tests/`（`memory_experience_*`） 覆盖索引读写双格式/损坏自愈/重建差异/回填/字段保留、预处理/同义词/强信号、V1/V2 评分与阈值/衰减/top-k/超时、低质量惩罚与硬过滤、注入格式与预算、反馈 64/12/15 检测/降级/正面标记/空命中、预取门控/错误签名/非阻塞附件/序列化、列表/读取/删除、`REFINE_INSTRUCTIONS` 与常量、插件生命周期，确认 RED。
- [x] 4.2 Implement：在单一 crate 内新增 `memory_experience` 子模块（索引管理、预处理、V1/V2 检索、文档重排、反馈检测、lastHitTracker、预取门控与附件、事件发射、turn end 订阅、env_access/settings、服务发布与常量）。
- [x] 4.3 Verify：运行 memory-experience 测试与 fmt/clippy 局部检查，确认 GREEN 并提交。

## 5. memory_migration 子模块

- [x] 5.1 Write tests：在 `memory-management/tests/`（`memory_migration`） 覆盖类型反向映射、描述生成、MEMORY.md 去重追加、标记幂等、dry-run、非 active/未知跳过、单条错误继续、首次召回事件订阅触发迁移、插件生命周期，确认 RED。
- [x] 5.2 Implement：在单一 crate 内新增 `memory_migration` 子模块（ContextFS 扫描/映射/写入/标记/报告、服务、事件订阅、插件适配）。
- [x] 5.3 Verify：运行 memory-migration 测试与 fmt/clippy 局部检查，确认 GREEN 并提交。

## 6. 清单、装配与最终验证

- [x] 6.1 Implement：保持 `contracts/core-plugins.json` 单一 `memory_management` 条目（不登记五个/13 个 plugin_id），运行目录生成脚本；保持单一 crate/workspace member，更新 bootstrap-runtime 从 `codeagent_plugin_memory_management` 引入五组件的挂载/退役与 bootstrap-plan 依赖顺序声明；更新 `docs/plugin-boundaries.md` 单一插件表/文档必要说明。
- [x] 6.2 Verify：运行单一 crate 五新子模块与 phase1 四个子模块测试、bootstrap 默认顺序/无重启/路由相关测试、`cargo fmt --all -- --check`、`cargo check --workspace --all-targets --locked`、受影响 clippy、三个 Python 门禁与 openspec 严格校验。
- [x] 6.3 Verify：执行 rb-verify 等价门禁流水线并记录真实输出；审查并清理本任务临时/持久化产物；提交最终修复。

## 7. 主会话检视修复

- [x] 7.1 Fix：`memory-global` 拒绝 managed/user 根之外的所有绝对/越界路径并返回 `PathForbidden`，补根外临时文件与同前缀兄弟目录拒绝测试。
- [x] 7.2 Fix：`memory-experience` 实现 `retrieve_experiences_async` 的 `tokio::select!` + `tokio::time::timeout` 真超时（V1 `TimeoutStage1` / V2 `TimeoutStage2`）与取消令牌取消，预取接入 payload 取消、替换与会话关闭取消并丢弃迟到结果；补慢路径超时/取消测试。
- [x] 7.3 Fix：`memory-experience` 增加 `tracing` 结构化 `cac_experience_retrieve` 打点（result_count/is_empty/duration_ms/exit_reason 0~6，V2 超时固定 timeout_stage2）与 `cac_experience_prefetch_collected` 打点，补字段与编码断言测试，说明 `cac_experience_extract_error` 归属后续阶段。
- [x] 7.4 Fix：`memory-agents` 的 `load_agent_memory_prompt` 先构建返回提示词，目录创建与索引校验改后台线程 fire-and-forget（失败仅 warn），更新测试覆盖首次悬空可见、后台清理、目录后台创建和失败不阻断。
- [x] 7.5 Verify：复核并补全 phase2 三个 agent TODO 与 phase1 两个 TODO 的 AR 编号/workaround/解除条件；更新 openspec design/tasks。
- [x] 7.6 Verify：重跑单一 crate 相关测试、受影响 clippy、bootstrap 编译/计划顺序、fmt 局部、边界/布局/catalog/openspec 校验并提交。
