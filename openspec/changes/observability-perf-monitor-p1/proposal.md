# Proposal: observability-perf-monitor-p1

## Why

旧系统（3.x）有 `/perf` 进程级性能自诊断模块：采样器启停、内存/CPU 快照、事件时间线、span 热点聚合共 5 条 `/api/v2/perf/*` 路由，SDK 的 gap client（TUI/ACP）按 internal 路由调用。契约与 DTO 已随内部 v2 契约目录进入本仓 `core-openapi` 与契约仓 `core-wire`，但 Core 侧没有路由实现，客户端迁移后访问 404。

本变更交付一个 observability 域新 L2 插件 `perf-monitor`，按 `old_perf.md`（逆向提取的 3.x 接口文档）1:1 复刻五条接口的行为、错误模型、环境变量、资源限制与可靠性不变量。插件是独立进程诊断：只挂载、采样与提供 HTTP 路由，不接入任何业务路径（用户 2026-12-22 明确定位：perf 只是进程监控，须足够独立；初版实现的三处业务路径 span 桥已全部移除）。timeline 只含 sample 事件，hotspots 保持接口形状但无 span 生产者。

## What Changes

- **本仓 CodeAgentCore**：
  - 新 crate `crates/core/plugins/observability/perf-monitor/`（`codeagent-plugin-perf-monitor`）：环形缓冲、定时采样器（内存 + CPU）、JSONL 持久化（轮转 + 三重清理）、运行时启停、五条 HTTP 路由（`src/http.rs`，`sdk_route!` + `register_contract` 挂 `/api/v2/perf/*`）。
  - `crates/core/bootstrap-runtime/`：`declared_http_routes()` 汇总新增 `HTTP_ROUTES`；三类 span 接线经 `PerfRecorderService` 记录（观测失败不影响业务）——工具分发网关新增 elapsed 计时（覆盖全部工具调用）、模型观测包装层新增完整墙钟 elapsed、存储写事务桥接现成观察者。
  - 环境变量 `CODEAGENT_PERF_*` 五个经 environment-management `declare!` 登记后读取。
- **契约仓 CodeAgentContracts**：
  - 新 crate `perf-monitor-contracts`：`PerfRecorderService` 服务槽（服务名 `codeagent.observability.perf`）与记录类型（span/counter/mark）。HTTP DTO 复用已有 `core-wire` 的 `perf` 模块，不新增。

## 兼容性基线

行为基线是 `old_perf.md`。逐接口行为、错误信封结构、环境变量默认值、limit 截断（timeline 50/200、hotspots 20/50）、幂等与降级语义、12 条可靠性不变量全部保持。声明的偏差见 design.md「兼容偏差清单」：V8 堆字段填 0、`eventLoopLagMs` 省略（旧系统本就未采集）、鉴权按方法级 read/write 映射（403 `error_code` 措辞不同）、`CODEAGENT_PERF_MAX_FILE_BYTES` 实际生效（旧系统声明但未消费，默认值不变）、span 的 `module` 名使用 Core 语义（tools/model/storage）而非 Node 模块名。

## 不包含

- `/api/v1/perf/*`（旧系统 V1 即空挂载 404，保持不注册）。
- `TokenScope` 新增 `perf:read`/`perf:write` 变体与逐字复刻 `auth.scope_insufficient`。
- 旧系统 JSONL 离线回读路径（`readPerfJsonl`——3.x 未被五条接口消费，timeline/hotspots 均读内存环形缓冲）。
- SDK 客户端侧 gap 合并逻辑（客户端仓职责）。
