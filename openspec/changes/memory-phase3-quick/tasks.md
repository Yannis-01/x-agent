# 记忆管理第三阶段四插件实施任务

## 1. 契约扩展与共享常量

- [x] 1.1 Write tests：在 `context-management-contracts/tests/memory_governance_contracts.rs` 覆盖四服务槽名称、phase3 类型默认值与 serde、`REFINE_INSTRUCTIONS` 共享常量与 `memory-experience` 重导出，确认 RED。
- [x] 1.2 Implement：在 `memory/{memory_eliminate,memory_auto_workspace,memory_auto_experience,memory_dream}/` 新增各插件 `types.rs`/`api.rs`/`service.rs`，在 `memory/common/constants.rs` 集中共享常量并导出；`memory-experience` 改为重导出共享 `REFINE_INSTRUCTIONS`。
- [x] 1.3 Verify：运行契约测试与 `memory-experience` 回归、fmt/clippy 局部检查，确认 GREEN 并提交。

## 2. memory_eliminate 子模块

- [x] 2.1 Write tests：在 `memory-management/tests/`（`memory_eliminate`） 覆盖配置默认/解析与非法回退、目录计数排除与不可读、阈值触发/未触发、三级分层判定与保护窗口、`memory-management/memory.delete` 事件、unlink 失败继续、`enforce_memory_limit` 同步层间重扫/取消/未超限无事件、遥测字段、服务槽与插件生命周期/工厂归属，确认 RED。
- [x] 2.2 Implement：在单一 crate 内新增 `memory_eliminate` 子模块（配置、扫描、分级淘汰、enforce 同步限额、事件发射器、tracing 遥测、env_access/settings、插件适配与服务发布）。
- [x] 2.3 Verify：运行 memory_eliminate 测试与 fmt/clippy 局部检查，确认 GREEN 并提交。

## 3. memory_auto_workspace 子模块

- [x] 3.1 Write tests：在 `memory-management/tests/`（`memory_auto_workspace_*`） 覆盖六步门控 15 项 reason 与非法配置 InternalError、10 条持久信号/9 组语义、信号优先级、eligible-delta 三类过滤与 covered range 端点保守降级、游标推进/不推进/校准/清理、主 agent 写入互斥、固定 N 轮、熔断冷却重试闭环、入口守卫链、目录扫描超时与统计补充、工具白名单投影/refresh/defer_loading/canUseTool、idle timeout、提取主流程事件/系统消息/索引校验、session start inject 开关/建目录/悬空清理/双层截断/prompt section 注册注销、10 章节模板自定义回退/update prompt/empty/compact 截断/会话笔记读写、session.closed 排空与插件生命周期/工厂归属，确认 RED。
- [x] 3.2 Implement：在单一 crate 内新增 `memory_auto_workspace` 子模块（门控与信号、covered range/eligible delta、熔断、工具投影、扫描与提示词、会话记忆模板与文件、提取协调器、可注入 fork 端口与子代理适配、prompt section、事件订阅与 settings/env、服务发布）；按 TODO 纪律记录外部缺口。
- [x] 3.3 Verify：运行 memory_auto_workspace 测试与 fmt/clippy 局部检查，确认 GREEN 并提交。

## 4. memory_auto_experience 子模块

- [x] 4.1 Write tests：在 `memory-management/tests/`（`memory_auto_experience_*`） 覆盖门控/独立触发失败隔离、per-session coalescing 与 trailing 上限、三步提取提示词、轨迹读取、写入路径发现、memory-management/memory.write/experience_saved/索引重建与 MEMORY.md 清理、session.closed 排空、服务槽与插件生命周期/工厂归属，确认 RED。
- [x] 4.2 Implement：在单一 crate 内新增 `memory_auto_experience` 子模块（配置与开关、状态机、提示词、轨迹与路径发现、可注入经验执行端口与子代理适配、索引维护接缝、事件/遥测、turn end/session.closed 订阅、插件适配与服务发布）。
- [x] 4.3 Verify：运行 memory_auto_experience 测试与 fmt/clippy 局部检查，确认 GREEN 并提交。

## 5. memory_dream 子模块

- [x] 5.1 Write tests：在 `memory-management/tests/`（`memory_dream_*`） 覆盖总门控与调用方守卫、cheapest-first 调度与节流、跨进程锁竞争/过期回收/回退/后写者胜、5 阶段提示词与 REFINE_INSTRUCTIONS 常量嵌入、错误脱敏、活动报告前后快照/归档注释/stats/Follow-up/同日追加、整理后索引重建/指针校验/memory.write/事件与插件生命周期/工厂归属，确认 RED。
- [x] 5.2 Implement：在单一 crate 内新增 `memory_dream` 子模块（配置与开关、调度门控、整理锁与进程探测、5 阶段提示词、DreamTask 注册表与后台执行、可注入整理执行端口与子代理适配、活动报告、整理后同步、SSE/遥测、事件订阅与插件适配、服务发布）。
- [x] 5.3 Verify：运行 memory_dream 测试与 fmt/clippy 局部检查，确认 GREEN 并提交。

## 6. 清单、装配与最终验证

- [x] 6.1 Implement：保持 `contracts/core-plugins.json` 单一 `memory_management` 条目（不登记四个/13 个 plugin_id），运行目录生成脚本；保持单一 crate/workspace member，更新 `bootstrap-runtime` 从 `codeagent_plugin_memory_management` 引入四组件的挂载/退役与 `bootstrap-plan` 依赖顺序声明；更新 `docs/plugin-boundaries.md` 单一插件说明。
- [x] 6.2 Verify：运行单一 crate 四新子模块与契约/phase1/2 回归测试、bootstrap 默认顺序/无重启/路由测试、`cargo fmt --all -- --check`、`cargo check --workspace --all-targets --locked`、受影响 clippy、三个 Python 门禁与 `openspec validate memory-phase3-quick --strict`。
- [x] 6.3 Verify：执行 rb-verify 等价门禁流水线并记录真实输出；审查并清理本任务临时/持久化产物；确认外部 TODO 列表与无范围内偷懒 TODO；提交最终修复。
