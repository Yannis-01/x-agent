# Agent协同 · 子代理设计：关键技术选型

> 本文是 [Agent协同 · 子代理（Subagent）设计](../subagent.md) 的一部分，包含原设计文档的第 3.1.6.2 节。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 3.1.6.2 关键技术选型

### 1. 选型清单

| 组件/依赖名称 | 版本 | 类型 | 用途 | 引入原因 | 替代方案 | 许可证 | 备注 |
|---|---|---|---|---|---|---|---|
| tokio | 1.x | 开源库 | 异步运行时 | 子代理后台执行、续命阻塞等待、SSE 事件推送、超时控制、轮询定时器 | async-std / smol | MIT | 与 `native/Cargo.toml` workspace 依赖对齐 |
| serde / serde_json | 1.x | 开源库 | 序列化/反序列化 | 代理定义解析（.md frontmatter/.json）、会话记录读写、SDK HTTP API 入参出参、恢复候选序列化 | 手写 JSON 解析器 | MIT/Apache-2.0 | 与 workspace 依赖对齐 |
| anyhow | 1.x | 开源库 | 错误处理 | 子模块内部错误传播，对外错误用 `thiserror` 定义枚举 | thiserror-only / 手写 Error | MIT/Apache-2.0 | 内部用 anyhow，对外用 thiserror |
| thiserror | 2.x | 开源库 | 错误类型定义 | 定义 `AgentCoordinationError` 枚举的子代理相关变体，对外暴露结构化错误 | anyhow-only | MIT/Apache-2.0 | 对外错误必须结构化 |
| regex-lite | 0.1.8 | 开源库 | 正则匹配 | 代理定义解析（frontmatter 提取）、工具白/黑名单匹配、路径通配符 | regex（体积大）/ glob | MIT/Apache-2.0 | 与 workspace 依赖对齐 |
| dunce | 1.0 | 开源库 | 路径归一化 | 代理定义文件路径、输出文件路径、临时工作区路径 canonical 化，跨平台 | std::fs::canonicalize（Windows UNC 问题） | MIT/Apache-2.0 | 与 workspace 依赖对齐 |
| chrono | 0.4 | 开源库 | 时间戳 | 子代理任务起止时间、恢复候选时间、通知超时 | time / std::time | MIT/Apache-2.0 | 与 workspace 依赖对齐 |
| tracing | 0.1 | 开源库 | 日志追踪 | 子代理全链路 span（派发→执行→通知→恢复） | log / slog | MIT | 与 workspace 依赖对齐 |
| parking_lot | 0.12 | 开源库 | 同步原语 | RwLock/Mutex（会话级/项目级状态读写锁，比 std 更快无中毒） | std::sync::RwLock | MIT/Apache-2.0 | 读多写少场景优化 |
| 任务运行时端口（`TaskRuntimePort`，已交付） | - | 内部端口 | 任务运行时 | 后台/继承型子代理登记任务、进度/终态通知；唯一实现是 `ports/task_jobs.rs::TaskJobsRuntime`，映射到任务注册表（`codeagent.execution.task-jobs`），`is_available()` 恒为 `true` | 子模块内联实现任务运行时 | 内部 | **端口与实现均已交付**，服务槽在契约仓 `task-jobs-contracts::services`，见 §2.1.1 |
| 权限与审批（permission + authorization_and_approval） | - | 内部服务 | 权限决策 | 父级调用与子代理内部工具调用均由 Tool Runtime guard/审批链裁决；后台 ask 无应答即拒绝 | 直接调用权限模块 | 内部 | 子代理只提供身份与 `tool_policy`，见 §2.2 |
| 事件发布（预留） | - | 内部机制 | 事件发布 | `ctx.emit` + bootstrap `EventMapping`；当前 task.* 无发射/无映射（Noop） | tokio::broadcast / crossbeam | 内部 | 预留，见 §2.3 |
| SettingsProvider | - | 内部组件 | 配置持久化 | 代理定义文件路径解析、门控阈值读取 | 直接 readFileSync | 内部 | 依赖注入 |
| SessionService / SessionForkService | - | 内部服务 | 会话与会话分叉 | 普通子代理 `create_session(session_id=agent_id, parent_session_id)` 建子会话；继承型 `fork_session` 得子会话；open/close/delete/list_children | 直接调用 session 包 | 内部 | 依赖注入；子代理标识 = 子会话 ID（必须 UUID） |
| ToolRuntimeService | - | 内部服务 | 工具注册与执行 | `apply` 注册 `Agent` 工具定义（executor 内嵌）；调用经 prepare/invoke；guard/审批链由权限插件注册 | 直接调用 tools 包 | 内部 | 依赖注入；工具定义不含 checkPermissions |
| WorkspaceProvider | - | 内部组件 | 工作区/工作树 | 继承型子代理临时工作区创建与收尾 | 直接调用 git | 内部 | 依赖注入 |

### 2. 选型对比说明

#### 2.1 异步运行时选型对比

| 对比维度 | tokio | async-std | smol |
|---|---|---|---|
| 生态完善度 | 最完善 | 中 | 低 |
| 与 workspace 依赖一致 | 是（`native/Cargo.toml` 已用） | 否 | 否 |
| 后台任务 spawn | `tokio::spawn` | 有 | 有 |
| 续命阻塞等待 | `tokio::sync::oneshot` | 有 | 有 |
| 心跳/轮询定时器 | `tokio::time::interval` | 有 | 有 |
| 结论 | **选用** | 不选用 | 不选用 |

#### 2.2 错误处理方案对比

| 对比维度 | anyhow + thiserror 组合 | anyhow-only | thiserror-only |
|---|---|---|---|
| 内部错误传播 | anyhow 简化 `?` 传播 | 简化 | 需手动 From |
| 对外错误结构化 | thiserror 派生枚举 | 无结构 | 结构化 |
| SDK 错误码映射 | 枚举变体映射 HTTP 状态码 | 难 | 直接 |
| 结论 | **选用** | 不选用 | 不选用 |

#### 2.3 子代理执行形态对比：同步 vs 后台 vs 继承型 fork

| 对比维度 | 同步子代理 | 后台子代理 | 继承型 fork |
|---|---|---|---|
| 上下文来源 | 新上下文 + 系统提示 | 新上下文 + 系统提示 | 继承父消息 + 父系统提示 |
| 生命周期 | 跟随父回合，阻塞 | 独立任务，可跨回合 | 强制后台，可跨回合 |
| 任务登记（`TaskRuntimePort`） | 否（不独立生命周期） | 是（`register`） | 是（`register`） |
| 隔离 | 可选临时工作区 | 可选临时工作区 | 可选临时工作区（默认不隔离，沿用父会话工作目录） |
| 结果回传 | 直接作为工具结果返回 | 通知 + 输出文件 + 查询入口 | 通知 + 输出文件 |
| 父回合占用 | 是（一等到底） | 否（立即返回标识） | 否（强制后台） |
| 最大轮次 | 无特殊限制 | 无特殊限制 | 200 轮 |
| 适用场景 | 下一步依赖结果 | 长任务、可并行 | 需完整背景的再派发 |
| 主要代价 | 父回合被占用 | 结果延迟、需恢复机制 | 上下文成本高、与父级共用工作目录，需自行避让并发写 |
| 仅交互式会话 | 否 | 否 | 是 |
| 结论 | 三态并存，由派发层按优先级链决定 | 同左 | 同左 |

---

