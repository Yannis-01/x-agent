## Context

Hooks 详细设计 §3.1.6.3.3、§3.1.6.3.12、§3.1.6.5.6 定义声明式行为。用户决定以业务 crate 发布的原生契约为接入点。当前工作区已有工具、会话快照和配置适配，以及部分未提交的回归覆盖。

### 横切约定

策略为翻译后按 Rust 契约重组。权威源为 CodeAgentDesign 的 Hooks 详细设计、Cordis-RS 架构设计及 CodeAgentContracts 中与 Core 锁定版本对应的契约。直接声明式调用与 hooklist 保持兼容。审批归 permission-approval，配置归 SettingsProvider。延后项在真实接缝附近注明所缺的上游能力。

### 知识路由

RustBot 知识路由工具未在当前会话公开，按本地契约和代码核对。

## Goals / Non-Goals

完成现有业务事件可表达的声明式 Hook 语义，输出按事件列明已满足、缺失和责任 crate 的映射表。完整业务语义依赖真实触发及输出消费。已有事件只有局部语义时，接入可验证的部分并准确记录范围。

## Decisions

### 文件结构

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| hook-management/src/plugin.rs、src/plugin/*.rs、Cargo.toml | 以业务 crate 的类型化事件装配转换，并维护调用关联和生命周期 | 工具 before/rewrite 契约、Loop 事件契约、Hooks 详细设计 §3.1.6.3.3 | 1 |
| hook-management/src/{exec,config,lifecycle,merge}/** | 仅在适配需要时调整已有状态与执行逻辑 | Hooks 详细设计 §3.1.6.3.2、§3.1.6.3.12、§3.1.6.3.14 | 1 |
| hook-management/tests/**、core/bootstrap/tests/integration/declarative_hooks.rs | 从实际 Cordis 与工具运行时入口验证适配 | 本 change spec | 1 |
| hook-management/event-compatibility.zh.md、README*.md | 跟踪原生挂点、输入、输出及缺口 | Hooks 详细设计 §3.1.6.5.6 | 1 |
| Cargo.lock | 与 manifest 同步 | Core workspace 构建 | 1 |

### D1-1. 工具阶段

Tool Runtime 通过 owned producer 派发改写事件。以运行时可信调用身份关联后续权限阶段，原始工具 ID 可在不同原生调用中重复。改写阶段运行 Hook 一次并返回完整参数，权限阶段沿 waterfall 合并决定，独立权限以及用户审批维持各自的所有权。对无前置改写生产者的路径保留能正确应用权限决定的行为。清理覆盖终止、超时和退役。完成通知按实际业务结果转换。

### D1-2. Loop 与其他业务阶段

逐一查证 Core 真实生产路径、锁定版本契约、作用域和输出消费者。Loop 的续推 waterfall 目前只在错误重试路径触发，其语义与正常停止的 Stop 事件分别核对。Loop 工具阶段仍是占位。仅当真实契约具有可靠入参、时序、路由和输出消费者时连接相应阶段。模型调用如可通过现有服务正确传递权限、预算和取消，可在 Hooks 内适配。上游缺口在映射表以及最接近的真实接缝注释中记录。

## Test Design

| 行为 | 前置 | Test Function | Type | 期望值 |
|---|---|---|---|---|
| 改写与决定关联 | 已配置 PreToolUse 并由实际 Tool Runtime 准备并调用工具 | tool_runtime_applies_rewrite_and_reuses_pre_tool_use_decision | sdv | 改写生效，拒绝阻止工具调用，每次调用只执行一次 |
| 决定合并 | 原生 before waterfall 有 Hook 结果 | native_tool_before_waterfall_receives_hook_deny_and_ask | sdv | deny 和 ask 分别返回原生类型 |
| 结果事件适配 | 工具成功或实际执行失败 | native_tool_result_delivers_post_hook_text_effects | sdv | 对应声明式 Hook 的文本结果交给宿主 |
| 权限请求 deny 终裁 | Bootstrap 装配声明式 Hooks、Tool Runtime 与 permission-approval，工具调用进入 ask | bootstrap_permission_request_deny_stops_before_approval | sdv | Hook deny 在执行前终止，工具 executor 不运行，结果为带 Hook 原因的 Denied |
| 权限请求 ask/defer 延续审批 | 同上，Hook 返回 ask 或 defer | bootstrap_permission_request_ask_waits_for_user_reply | sdv | 生成待审批请求；用户允许后工具执行，拒绝后工具终止，审批所有权仍在 permission-approval |

验证新接入的业务事件时增补其真实调用场景。缺口表约束来源为详细设计 §3.1.6.5.6 和对应业务调用点。

## Review Focus

复用工具 ID 的不同调用应隔离。下游错误不得抹去已确定的拒绝或授权工具执行。调用结束和插件退役应释放待消费记录。确认候选事件的发布语义及返回值接收方，避免把占位路径标成可用。

