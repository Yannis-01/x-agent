# Agent协同 · Agent Team 设计：关键技术选型

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.2 节。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 3.1.6.2 关键技术选型

> **实现状态**：✅ 选型已落地（下表 6 项均为仓库既有基础依赖）；本模块**不新增任何第三方依赖**，上游能力全部经服务槽消费（`TaskService` / `AgentRuntimeService` / `ToolRuntimeService` 等，见 §3.1.6.1 服务槽表）。

### 1. 选型清单

| 组件/依赖名称 | 版本 | 类型 | 用途 | 引入原因 | 替代方案 | 许可证 | 备注 |
|---|---|---|---|---|---|---|---|
| tokio | 1.x | 开源库 | 异步运行时 | 成员 `run_agent` / `wait_submission` 的异步驱动、关闭协商等待与解散轮询、15s 心跳与阶段超时定时器 | async-std / smol | MIT | 不加跨语言构建，不自建 runtime；与 workspace 版本对齐 |
| serde / serde_json | 1.x | 开源库 | 序列化/反序列化 | `TeamManifest` / `TeamMessage` 读写、13 类协议消息、事件与 REST 出入参（`core-wire` 统一 `#[serde(deny_unknown_fields)]`） | 手写 JSON 解析 | MIT/Apache-2.0 | 字段名 snake_case，会话 ID 例外为 `sessionID` |
| thiserror | 2.x | 开源库 | 错误类型定义 | 定义本模块错误枚举（团队已存在 / 能力关闭 / 邮箱写入失败 / 成员不存在等），对外只暴露结构化错误 | 通用错误上下文库 / 手写 `Display`+`Error` | MIT/Apache-2.0 | 对外错误必须结构化，供 HTTP 状态码映射 |
| chrono | 0.4 | 开源库 | 时间戳 | 档案创建时间、`team.inbox.message` 的 `timestamp`、审批 `expiresAt`、保留期计算 | `std::time::SystemTime` + 手写格式化 | MIT/Apache-2.0 | 需要 RFC 3339 字符串输出；**超时计时另用单调时钟** |
| tracing | 0.1 | 开源库 | 日志追踪 | `team.approval` / `team.member_exit` / `team.mode_change` / `subagent.dispatch` 等结构化日志点 | log / slog | MIT | 正文固定一句话，变化值放属性；禁止写入提示词、消息正文、审批参数、文件内容、本机绝对路径 |
| uuid | 1.x | 开源库 | 唯一标识 | 成员 `agent_id` / 会话 ID（`CreateSessionParams.session_id` 必须是 UUID 形状）、审批 correlation 标识 | 自增 + 时间戳拼接 | MIT/Apache-2.0 | 与 `SessionId` 形状约束一致；`TaskId` 由 `TaskService` 生成，不在此列 |

#### 1.1 已移除的依赖与理由

旧版选型清单中的 5 个库在本期**全部删除**，理由是它们所解决的问题在 v2 中已不存在或不成立：

| 旧用途 | 为什么不再需要 |
|---|---|
| 跨进程文件锁（团队档案并发读改写） | 不需要文件锁。团队档案是单写者文件：写方只有持有该团队内存态的插件实例，落盘统一走 `FileStore::write_text`（`FsWriteIntent::ReplaceIfVersion` 内部即"临时文件 + fsync + rename"，原子替换）并校验 `revision`，读方永远读不到半截内容；读失败或损坏保留原件。跨进程并发写同一档案的场景本期不存在（分屏成员 ⛔ 后置）；后置之后也设计为"每成员一个租约文件、只有成员自己写"，单写者 ⇒ 仍不需要文件锁 |
| 邮箱并发写重试 + 退避 | 不需要。邮箱已改为**每个 (发送者, 收件人) 一个 `.jsonl`、单写者**，多写者写同一文件被设计禁止；读方按目录扫描 + 只读尾部，写入原子替换或 `append_jsonl` |
| 第三方读写锁/互斥量库 | 不需要。本模块的进程内共享态只有会话级档案缓存与邮箱视图，临界区短且不跨 await，`std::sync::{RwLock, Mutex}` 足够；`std` 原语无额外依赖、无许可证评审，且"中毒"语义在 panic 已由 worker 边界收敛的前提下不需要额外包装 |
| 路径 canonical 化库 | 不需要。路径解析统一走 `FileStore::resolve` / `stat`，团队目录直接由 `{config_home}/teams` 拼接，不做自定义 canonical 化；需要归一化的场景由 `fs` 插件承担 |
| 正则匹配库 | 不需要。本模块没有正则需求：路径白名单由 `permission` 插件的系统白名单与路径安全判定负责，消息摘要截断按字符边界截取即可 |
| 通用错误上下文库 | 不需要。跨插件错误以契约错误枚举传播（`AgentError` / `ForkError` / `SessionError`），本模块对外只暴露 `thiserror` 派生的结构化枚举；引入两套错误类型会让 HTTP 状态码映射变模糊 |

> 说明：本模块**不引入 panic 捕获**（panic 由 agent-runtime 的 worker 边界收敛为 `AgentError::WorkerFaulted` / `InstanceFaulted`），因此也不需要"错误上下文库 + 捕获宏"这一组合。

### 2. 选型对比说明

#### 2.1 异步运行时选型对比

| 对比维度 | tokio | async-std | smol |
|---|---|---|---|
| 生态完善度 | 最完善 | 中 | 低 |
| 与 workspace 依赖一致 | 是（`AgentRuntimeService` / `ToolRuntimeService` 同栈） | 否 | 否 |
| 关闭协商等待 | `tokio::sync` 通道（`wait_submission` 已提供） | 有 | 有 |
| 15s 心跳与阶段超时定时器 | `tokio::time::interval` / `timeout` | 有 | 有 |
| 解散团队轮询（最长 10s，每 500ms 一轮） | `tokio::time::sleep` + 循环 | 有 | 有 |
| 结论 | **选用** | 不选用 | 不选用 |

#### 2.2 错误处理方案对比

| 对比维度 | thiserror 派生枚举（选用） | 通用错误上下文库 + thiserror 组合 | 通用错误上下文库单用 |
|---|---|---|---|
| 内部错误传播 | 需手动 `From` / `map_err`（本模块错误面窄，可接受） | `?` 直接传播，最省事 | 最省事 |
| 对外错误结构化 | 枚举变体即契约，最直接 | 枚举 + 上下文两套，边界易混 | 无结构，无法映射 |
| REST 错误映射（找不到 / 参数错误 / 服务端错误） | 枚举变体直接映射状态码 | 需先降级为枚举 | 需字符串匹配 |
| 与 `AgentError` / `ForkError` / `SessionError` 对接 | 逐变体显式转换，语义清晰 | 两层转换 | 只能透传字符串 |
| 依赖数量 | 1 | 2 | 1（但功能不足） |
| 结论 | **选用** | 不选用 | 不选用 |

#### 2.3 成员执行形态对比（原"运行位置后端对比"）

本期只有 in-process 一种形态可交付；tmux / iTerm2 分屏**后置**，后置原因是硬约束而非工期偏好：**`run_agent` 只能驱动本进程内的实例**——跨进程成员无法被创建、也无法被 `status` / `abort` / `dispose` / `wait_submission` 观察，必须先具备独立进程 + IPC 桥 + 跨进程租约，才能讨论分屏。

| 对比维度 | in-process | tmux 分屏 | iTerm2 分屏 |
|---|---|---|---|
| 当前可用性 | ✅ 本期唯一实现形态（已交付） | ⛔ 后置 | ⛔ 后置 |
| 进程形态 | 同进程 | 独立进程 | 独立进程 |
| 驱动方式 | `TaskService.register` + `AgentRuntimeService::run_agent` + `wait_submission` | 需 IPC 桥转发用户输入与结果 | 需 IPC 桥转发 |
| 身份建立 | `AgentOptions.extras`（冻结快照） | 启动参数 + 会话级团队上下文（跨进程读 session-meta） | 启动参数 + 会话级团队上下文 |
| 存活判定 | 运行时信号（`status()` + `loop-stage` 事件）+ 内存阶段记录 | 只读租约文件（每成员一个、成员自写、原子替换） | 只读租约文件 |
| 崩溃后行为 | 随 leader 进程一同结束，`InstanceFaulted` 可观测 | 独立进程可能继续运行，需租约 TTL 兜底 | 同 tmux |
| 依赖缺口 | 团队子模块已落地；仅缺 Task 插件（`TaskService`）代码落地 | 独立进程 + IPC 桥 + 跨进程租约（全部 ⛔ 不存在） | 同 tmux，另限 macOS |
| 结论 | **本期选用** | 不选用（后置） | 不选用（后置） |

#### 2.4 邮箱并发写策略对比

| 对比维度 | 每 (发送者, 收件人) 单写者文件 + 原子写（选用） | 全局单文件 + 跨进程文件锁 |
|---|---|---|
| 写方冲突 | 无（设计上禁止多写者写同一文件） | 有，必须加锁 |
| 失败模式 | 单文件损坏只影响一对收发关系 | 一个坏文件影响全团队 |
| 读代价 | 目录扫描 + 每文件只读尾部 | 需加锁读取全文 |
| 依赖 | 仅 `FileStore` / `StorageService` | 需文件锁能力（本期无此能力） |
| 结论 | **选用** | 不选用 |

