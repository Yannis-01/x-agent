# 请求上下文 pre 前置与请求级 option 设计

## Context

`get_request_context` 由 session-management 实现，收口三条依赖边：session 消息、context-prompt 系统提示、tools 工具清单。它当前在组装完 base 之后依次发布 `pre/context` 与 `post/context`，两个 hook 之间没有其他步骤。

现状：

- `request_context`（`session-management/src/codeagent/context/request.rs`）：读消息视图 → 读工具 → `base_request`（提示词 + adapter 消息）→ `apply_pre_context` → 立即 `apply_post_context`。
- `PreContextPayload` / `PostContextPayload` 都带 `messages` 与 `tools`；`PreContextDecision` / `PostContextDecision` 的覆盖项相同。
- `decide`（`context/hooks.rs`）只取 waterfall 链条的 `Output`，mapper 对载荷的改写不会回到装配，goal 的工具隐藏因此不生效。
- `set_system_prompt` / `append_system_prompt` 是会话级持久登记，无法表达一次性覆盖。

约束：

- `ContextContextApi` 定义在 CodeAgentContracts 仓的 `context-management-contracts`，本仓通过 git 依赖引入；签名变更必须同时改契约仓。
- 责任田：`context-management` 目录与 `bootstrap`；本次已获准改 `agent-runtime` 调用点与各 crate 的测试假实现。
- 外部契约仓与 Core 分仓，提交与 PR 需要分开处理；本地联调用 `[patch]`。

### 横切约定

策略: 自主设计

- 契约类型与事件在 CodeAgentContracts `crates/context-management-contracts`；Core 只在本地 crate 引用它们。
- 插件只使用 `cordis-plugin-sdk`；waterfall 经 `PluginRunContext` 根上下文派发。
- 日志只记事件名与错误分类，不记会话内容、提示词正文与工具参数。
- 测试放在 crate 的 `tests/`；`src/` 不放内联用例。
- 生产代码不新增 `unwrap` / `expect`；数值字面量带类型后缀。
- 契约仓与 Core 的改动必须能分别编译：契约改动不依赖 Core，Core 依赖契约新版本。

## Goals / Non-Goals

**Goals:**

- `pre/context` 回到装配起点：载荷携带 `session_id`、`revision`、`model`、`query_source`、原始会话消息、工具清单；订阅方可改写 `model` / `query_source` / `messages` / `tools`，也可直接 `Return` 一个 `RequestContext` 短路。
- `get_request_context` 增加 `option: Option<RequestContextOption>`，六个覆盖项只对当次请求生效，不登记、不落盘。
- 让 goal 的 mapper 删工具真正进入请求与系统提示生成。
- 保持 `post/context` 的最终覆盖语义不变。

**Non-Goals:**

- 不实现具体订阅方；不接 subagent fork-prefix、btw、compact 的 option 使用。
- 不改请求级附件的收集时机（仍在 pre 之前完成）。
- 不改 `RequestContext` 字段、wire DTO、HTTP 响应、`/context` 统计口径。
- 不改会话级 `set_system_prompt` / `append_system_prompt` 的持久语义。

## Decisions

| # | 决策 | 理由 |
|---|---|---|
| D1 | pre 载荷 = `session_id`、`revision`、`model`、`query_source`、`messages`（原始会话消息）、`tools` | 订阅方看到“即将装配的输入”；goal 等 mapper 可直接改工具/消息 |
| D2 | `PreContextDecision` 改为 `Continue(PreContextPayload)` / `Return(RequestContext)` | 一个类型同时表达“继续用（可能被改写的）输入装配”和“直接返回上下文”；pre 不再保留覆盖项 |
| D3 | `session_id` / `revision` 在 pre 中只读；可改写 `model` / `query_source` / `messages` / `tools` | 视图、附件收集、工具清单先按原值读出；允许改目标就得重读，重读会冲掉订阅方刚改的消息/工具 |
| D4 | 载荷是权威输入：pre 之后不再重读会话视图与工具目录 | 一次读取、改写在最终结果里可见；`model` 改动时工具清单由订阅方自行保持一致 |
| D5 | option 作为当次装配输入：工具覆盖在生成系统提示之前生效，系统与消息覆盖在各自阶段末尾生效 | 满足“装配输入”语义：工具影响提示词；消息在 adapter 转换后、post 之前生效 |
| D6 | override 与 append 同时给出时先 override 再 append；option 在会话级提示词替换链之后应用 | 调用方显式配置优先于会话级登记；append 接在最终结果末尾 |
| D7 | option 在 pre 之后、post 之前应用；post 的 `Final` 仍是最后一环 | pre 管输入、option 管本次装配、post 管最终覆盖 |
| D8 | pre 分发失败按 fail-open 用原始输入继续；`Return` 直接返回，不再应用 option、不再发布 post | 与现有 fail-open 口径一致；短路由订阅方对最终上下文负责 |

### 契约

位置：CodeAgentContracts `crates/context-management-contracts/src/context/context/`。

```rust
// types.rs
#[derive(Clone, Debug, Default)]
pub struct RequestContextOption {
    pub system_override: Option<Vec<SystemBlock>>,
    pub system_append: Vec<SystemBlock>,
    pub tools_override: Option<Vec<ToolSchema>>,
    pub tools_append: Vec<ToolSchema>,
    pub message_override: Option<Vec<AdapterMessage>>,
    pub message_append: Vec<AdapterMessage>,
}

// events.rs
pub struct PreContextPayload {
    pub session_id: SessionId,
    pub revision: Option<MessageRevision>,
    pub model: ModelRef,
    pub query_source: QuerySource,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSchema>,
}

pub enum PreContextDecision {
    Continue(PreContextPayload),
    Return(RequestContext),
}
```

`ContextPreContextEvent::Output` 仍为 `PreContextDecision`；`PostContextDecision` / `PostContextPayload` / `SystemMessageEdit` 不变。

`api.rs` 的签名在末尾追加 `option: Option<RequestContextOption>`。

### 组装流程

```
读消息视图（指定修订为精确快照；最新修订先收集并写入请求级附件再重读）
  → 读工具目录
  → 构造 PreContextPayload { session_id, revision, model, query_source, messages, tools }
  → 分发 pre/context
       分发失败       → fail-open，用原始输入继续
       Return(ctx)    → 直接返回 ctx（应用 option、post 均跳过）
       Continue(in)   → 用 in 继续
  → option.tools_override / tools_append → 生效工具清单
  → 用生效工具清单生成系统提示 → 会话级替换链 → option.system_override / system_append
  → 静态附件 + in.messages → adapter 转换 → option.message_override / message_append
  → 构造 RequestContext（session_id 取调用方入参；model / query_source 取 in；revision 取初始视图
    已解析的 MessageRevision）
  → 分发 post/context → 应用 Final 覆盖项
```

附件收集仍在 pre 之前完成，使用调用方传入的 `model` / `query_source`；pre 改写这两项不回溯已经完成的收集。

### 文件结构

| 仓库 | 文件 | 职责 | 依据 |
|---|---|---|---|
| CodeAgentContracts | `crates/context-management-contracts/src/context/context/types.rs` | 新增 `RequestContextOption` | spec §1 |
| CodeAgentContracts | `crates/context-management-contracts/src/context/context/events.rs` | `PreContextPayload` 加 `revision`、`messages` 改类型；`PreContextDecision` 改枚举 | spec §2 |
| CodeAgentContracts | `crates/context-management-contracts/src/context/context/api.rs` | `get_request_context` 加 `option` 参数与文档 | spec §3 |
| Core | `crates/core/plugins/context-management/session-management/src/codeagent/context/mod.rs` | 实现签名补 `option` | spec §3 |
| Core | `crates/core/plugins/context-management/session-management/src/codeagent/context/request.rs` | 新流程、option 应用、`base_request` 改造 | spec §1/§3 |
| Core | `crates/core/plugins/context-management/session-management/src/codeagent/context/hooks.rs` | `decide` 终端接收载荷；pre 分发与 `Return` 处理 | spec §1/§2 |
| Core | `crates/core/plugins/context-management/session-management/src/codeagent/context_btw/runner.rs`、`compact/compact.rs` | 调用点补 `None` | spec §3 |
| Core | `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/context_assembly_invoke.rs` | 调用点补 `None` | spec §3 |
| Core | `session-controller`、`execution-plans`、`agent-runtime`、`bootstrap` 的测试假实现 | 签名补参数；`execution-plans` 的决策构造迁移 | spec §2/§3 |
| Core | `session-management/tests/**` | 既有用例补参数、pre 语义改写、新增 option 用例 | Test Design |

`goal/src/visibility.rs` 不改：payload 仍有 `query_source` 与 `tools`，mapper 仍返回载荷。

## Test Design

| 场景 | 输入及字面量期望 | 测试 |
|---|---|---|
| pre mapper 改工具 | 订阅方删掉工具 `get_goal`；请求 `tools` 不含它，系统提示按删减后的工具生成 | `pre_context_mapper_tools_reach_assembly` |
| pre mapper 改消息 | 订阅方追加一条 `Message::User`；`request.messages` 多一条且位置在末尾 | `pre_context_mapper_messages_reach_assembly` |
| pre Return 短路 | 订阅方返回固定 `RequestContext`；不再调用 post，返回内容与固定值逐字段一致 | `pre_context_return_short_circuits` |
| pre 无订阅方 / 分发失败 | 无订阅方、responder 返回 `None`、分发抛错；结果等于默认组装 | `pre_context_fail_open_*` |
| option system | `system_override = [X]`、`system_append = [Y]`；`system` 文本为 `["X","Y"]` | `request_option_overrides_and_appends_system` |
| option tools | `tools_override = []`、`tools_append = [Z]`；请求工具为 `[Z]`，系统提示按 `[Z]` 生成 | `request_option_overrides_and_appends_tools` |
| option messages | `message_override = [m]`、`message_append = [n]`；`messages` 为 `[m,n]` | `request_option_overrides_and_appends_messages` |
| option 不残留 | 第一次带 `system_override` 调用；第二次不带 option；第二次等于默认组装 | `request_option_is_not_persisted` |
| option 与 post 优先级 | option 覆盖 system；post 再 `Override`；最终为 post 的值 | `post_context_final_wins_over_option` |
| 既有 pre 覆盖项迁移 | 原 `pre_context_*` 覆盖项用例改到 post 或删除；post 覆盖仍生效 | `post_context_final_overrides_system_prompt_and_tools` |

## Risks / Trade-offs

- 契约签名变更会打断所有 `ContextContextApi` 实现者 → 仓内实现者全部在本次改动内；契约仓单独提交并先合入。
- pre 载荷消息改为会话消息类型，依赖 `AdapterMessage` 形态的订阅方需迁移 → 仓内只有测试与 goal；goal 不读 messages。
- 附件收集早于 pre：pre 短路时仍会写入本次收集到的附件 → 既有副作用，提供方控制幂等，不在本次改动。
- 契约未合并时 Core 无法编译 → 本地用 `[patch]` 联调；提交前确认契约已进入默认分支并刷新 `Cargo.lock`。
- `TODO(option)`：`model` 与 `tools` 的一致性不做校验，订阅方改 `model` 时自行保证工具清单匹配。

## Migration Plan

1. 契约仓基于 `origin/master`（已包含 Core 锁定的 `25e18cc`）起分支，提交契约改动并推 PR。
2. Core 本地用 `[patch."https://gitcode.com/rit-cac/CodeAgentContracts.git"]` 指向契约仓工作区，完成实现与验证。
3. 契约 PR 合入默认分支后，Core `cargo update -p context-management-contracts` 刷新 `Cargo.lock`，移除 patch，提交 Core PR。
4. 回滚：契约与 Core 同版本回退；`Cargo.lock` 跟随回退。
