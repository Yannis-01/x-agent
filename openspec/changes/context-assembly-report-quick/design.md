## Context

`/context` 报告（`src/codeagent/context/report.rs`）与请求上下文装配（`src/codeagent/context/mod.rs`、`context_attachments/*`、`context_prompt/*`）来自同一个 crate：`codeagent-plugin-session-management`。当前六处标注的现状：

| 位置 | 现状 | 事实 |
|---|---|---|
| `context_attachments/self_retained.rs:95` | `get_token(session, messages, &[], model, false)`，工具清单硬传空 | `ToolCatalogService::list_tools(session_id, model)` 已由 tool-runtime 的 `ToolCatalogProviderPlugin` 发布，且 `context/mod.rs` 的 `tools()` 已在用 |
| `context/report.rs:264` | `memory` / `skills` 分类经 `meter.api.get_token_category` 取数，失败即 0 | `ContextTokenMeterService` 已由 `src/plugin/codeagent/context_token_meter.rs` 发布；`get_token_category` 只在 `Tools` 有实现，其余分类一律 `EstimateFailed` |
| `context/report.rs:297` | 四类明细经 `meter.api.get_token_details` 取数，失败即空表 | 同上，`get_token_details` 恒 `Err`；`post/context/analyze` 事件目前**没有任何订阅方**（全仓 grep 仅本 crate 派发） |
| `context_prompt/context_prompt.rs:132` | 只登记 `product_preamble` / `harness` / `env_info_simple` | `PromptOpts.tools` 已是工具目录的当前清单；`ToolSearch` / `ExecuteTool` 是 tool-deferred-discovery 的常显工具名（`src/model.rs`） |
| `context_attachments/injection.rs:28` | 可见性只判空串 | 设计只写「注入决策（可见内容/预算/重复抑制）」，未定义可见内容规则；不得自拟 |
| `context/mod.rs:322` | `additional_working_directories` 恒空 | CLI headless `--add-dir` 只在单次运行内传参（`cli-headless-commands/src/port.rs`「They apply to this session only and are not stored anywhere」），`WorkspaceService` 只管 workspace 记录，无会话级附加目录端口 |

### 逐项决策

1. **X13 自留项工具 token**：`ContextAttachments` 经 `run.service_snapshot::<ToolCatalogService>()` 取当前代次已发布的服务（与 `meter()` / `context_window()` 同一条取服务路径），`token_usage` 把 `list_tools` 的结果交给 `get_token`。目录缺席或查询失败时**不产出附件**（沿用现有 `None` 语义，不按「只有消息」少报），并各留一条 debug。工具清单按会话与模型查询，不跨会话缓存。
2. **X7/X9 分类与明细**：明细归各业务域——技能域订阅 `post/context/analyze` 回填 `skill_info`（模型可见技能的 frontmatter 估算），子代理域订阅同一事件回填 `agents`（非内置定义）。context 侧只做两件事：给空种子、按明细汇总 `memory`/`skills` 分类值（`DETAIL_CATEGORY_SPECS`）。meter 的 `get_token_category` 不再承载跨域分类，`get_token_details` 只返回空种子，`SystemPrompt`/`Messages` 仍由 context 分类表就地计量。`memory_files`/`mcp_tools` 暂无订阅方（记忆文件加载器与异步 MCP 工具清单都不在本次范围）。

3. **P4 提示词段**：延迟工具检索指引段（`tool_search_guidance`，`priority = 10`、易失段）由**工具域** `tool-deferred-discovery` 注册：段内按 `ToolCatalogService` 本次请求清单判断是否含 `ToolSearch` / `ExecuteTool`，有则输出两步用法、无则空串。context-prompt 只保留产品前言、harness、环境信息三个内置段，不再查询工具目录。`memory` 段仍不注册：`PromptOpts` 无 query 字段，检索端口无法在此求值。
4. **X10 可见性规则**：设计（`详细设计-内核-上下文-上下文管理.md` §sr.attachments）只声明注入决策包含「可见内容」，没有给出任何判定规则；实现里自拟的 README / 围栏 / 纯排版规则在设计与源码中都无出处，已删除，保持「只拦空正文」。
5. **X3 附加工作目录**：由权限域注册 `additional_working_directories` 段（`permission/src/prompt_section.rs`，`priority = 90`、易失段），按 `PromptOpts.session_id` 读会话级目录并渲染；段随插件代次 defer 注销。context 不再查询目录，也不再把目录塞进组装入参。

6. **历史标注收口**：`context/mod.rs:238`、`:272`、`context/report.rs:80`、`:247`、`:286` 全部改成 `NOTE(...)`，说明「提供方已发布，此分支为防御性 fail-open」/「阈值归 compact-auto」。

### 横切约定

- 数字字面量带类型后缀（`400_usize`、`200_000_u64`）。
- 日志：固定句式 + 变化值进属性；不记提示词、模型输出、工具参数、本机绝对路径。新增 debug 统一 `target: LOG_TARGET`。
- 函数 ≤ 100 行，单文件除注释 < 1000 行；分类与规则一律表驱动。
- 不新增依赖；只用 `context_management_contracts` 已导出的端口类型。
- 责任田：只改 `crates/core/plugins/context-management/` 与 `crates/core/contracts/context-management-contracts/`（本次契约侧无需改动）。

### 文件结构

| 文件 | 改动 | 依据 |
|---|---|---|
| `src/codeagent/context_attachments/self_retained.rs` | `token_usage` 接入工具目录；新增 `tool_schemas` 与两条 debug | specs「自留项工具 token」 |
| `src/plugin/codeagent/context_attachments.rs` | InjectSpec 增加 `optional::<ToolCatalogService>()`（run 上下文取服务的前提） | specs「自留项工具 token」 |
| `src/plugin/codeagent/context.rs` | InjectSpec 增加 `optional::<MemoryService>()`（`/context` 记忆端口探测的前提；不声明时探测恒为 `false`） | specs「分类与明细口径」 |
| `src/codeagent/context/report.rs` | Memory 端口探测 + `NOTE(...)` 收口 | specs「分类与明细口径」 |
| `src/codeagent/context/mod.rs` | `NOTE(...)` 收口 + 附加目录说明 | specs「分类与明细口径」「附加工作目录」 |
| `src/codeagent/context_prompt/context_prompt.rs` | `tool_search_guidance` 段登记 + 其余段 `NOTE(...)` | specs「提示词段来源」 |
| `tests/codeagent_context_attachments/*.rs` | 自留项工具 token、可见性规则用例 | Test Design |
| `tests/codeagent_context_prompt/sections.rs` | 提示词段用例 | Test Design |
| `tests/codeagent_context/report.rs` | 分类/明细用例 | Test Design |
| `src/codeagent/context_token_meter/catalog_categories.rs` | 新增：skill / agents 两个分类的目录来源（frontmatter 逐条估算、非内置 agent 逐条估算） | specs「分类与明细口径」 |
| `crates/core/plugins/agent-permissions-and-security/permission/src/prompt_section.rs` | 新增：注册附加工作目录段 | specs「附加工作目录由权限域注入」 |
| `crates/core/plugins/tools-and-extensions/tool-deferred-discovery/src/prompt_section.rs` | 新增：注册延迟工具检索指引段 | specs「提示词段由内容所属域注册」 |
| `crates/core/plugins/tools-and-extensions/skill-management/src/analyze_details.rs` | 新增：订阅 `post/context/analyze` 回填 `skill_info` | specs「分类与明细口径」 |
| `crates/core/plugins/tools-and-extensions/subagent-management/src/analyze_details.rs` | 新增：订阅同一事件回填 `agents` | specs「分类与明细口径」 |
| 契约 `PromptOpts` | 收敛为 `session_id` + `model`（契约 MR rit-cac/AgentContracts !146） | specs「组装入参收敛」 |

rebase 复核（基线 `upstream/master` = `a172aa2de`，含 `!624`）确认上游**没有**实现本单元的任何一项：`token_usage` 仍传空工具清单、`get_token_category` 仍只实现 `Tools`、`injection.rs` 只新增 `STEER` 去重特例、`context_prompt.rs` 只移除提示词里的日期。因此六项实现全部保留，仅按新签名适配：`ToolCatalogApi::list_tools(session_id, agent: Option<&AgentIdentity>, model)`。上游在 `!624` 里把分类/明细失败分支的 debug 去掉了，本次保留留痕（分类/明细失败各一条 debug）。第二轮评审后，skill / agents 分类与明细改为在 meter 内真实实现，memory 与 memory_files 因缺记忆文件加载器返回错误、由调用方记 0 留痕。

### Test Design

| 用例 | 期望值 | 来源 |
|---|---|---|
| 工具目录在场：`token_usage` | 文本 `Current context usage: {tokens} tokens.`，`tokens` 含工具定义 | 假 meter 每条工具 `tool_tokens` × 工具数 + 每条消息 `message_tokens` |
| 工具目录缺席：`token_usage` | 不产出 `token_usage` 附件 | 现有 `None` 语义 |
| 工具清单含 `ToolSearch` | 提示词出现 `tool_search_guidance` 段文本 | specs 场景 |
| 工具清单不含检索工具 | 提示词无该段（字面量断言段数为 3） | specs 场景 |
| README 样板 / 超长围栏 / 纯排版 | `invisible_content` 返回对应规则名 | 规则表字面量 |
| 短正文 / 普通正文 | `None`（照常注入） | 规则表字面量 |
| 注入决策命中规则 | `DropReason::Visibility` 计数 +1 | 现有汇总日志口径 |
| memory 分类（meter 在场但提供方未实现） | 分类 0、明细空，报告不失败 | specs 场景 |
| memory 分类（meter 在场且提供方给数） | 分类取 meter 值 | 既有用例保持 |

### 验证

`cargo fmt`、`cargo clippy -p codeagent-plugin-session-management --all-targets`（无新增告警）、`cargo check --workspace --all-targets --locked`、`cargo test -p codeagent-plugin-session-management`、`python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`；黑盒：启动 `codeagent-core` 用 `prompt_async` 发消息跑 `/context`，另跑一次 `CODEAGENT3_ENABLE_TOKEN_USAGE_ATTACHMENT=1` 看自留项文本。
