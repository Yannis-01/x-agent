# 上下文装配报告接线（X13 / X7 / X9 / P4 / X10 / X3）

本单元收敛 `/context` 报告与请求上下文装配里六处「提供方已就绪但接线未落地」的历史标注，让每一处要么拿到真实数据，要么留下可诊断的缺口说明。

用户可感知的问题有三类：

- **自留项少计**：`token_usage` 自留项（`CODEAGENT3_ENABLE_TOKEN_USAGE_ATTACHMENT` 开启时注入）只把会话消息交给计量服务，工具定义（动辄上万 token）完全没计入，模型拿到的「当前上下文用量」系统性偏低。工具目录 `ToolCatalogService` 已由 tool-runtime 发布，此处仍按空清单计量。
- **分类数字来源不明**：`/context` 的 `memory` / `skills` 分类恒 0，代码上写的是「provider not implemented」，而实际提供方早已发布（`ContextTokenMeterService` 由本 crate 的 Cordis 适配器发布，`ToolCatalogService` 由 tool-runtime 发布）。读者无法区分「提供方没做」与「这一维度本身没有数据来源」。
- **注入内容不可见**：附件注入的可见性判定只拦空串，README 网页转贴、超长代码围栏、纯排版分隔内容照常写进会话并随请求发给模型，占预算又不产生信息。

同时补两处装配缺口：系统提示词段只登记了 3 个内置段（产品前言 / harness / 环境信息），工具检索指引与记忆段缺失；`PromptOpts.additional_working_directories` 恒空。

本单元不改 `CategoryOpts` 契约、不改其他插件、不改 memory-management，只用已发布端口与模块内可得数据接线。拿不到的维度按「debug 留痕 + 分类 0 + `NOTE(...)` 说明缺什么」处理，不伪造数值。

## 六项状态（第三轮：PromptOpts 收敛）

| 项 | 位置 | 结论 |
|---|---|---|
| X13 自留项工具 token | `context_attachments/self_retained.rs` | 接入 `ToolCatalogService`，工具定义 token 一并计入；目录缺席不注入 |
| X7/X9 分类与明细 | `context/report.rs`、各业务域 | 明细由**业务域订阅 `post/context/analyze`** 回填（技能域→`skill_info`、子代理域→`agents`）；context 侧按明细汇总 `memory` / `skills` 分类值，不直接依赖任何业务域 |
| P4 提示词段 | `context_prompt/context_prompt.rs` + 各域 | 延迟工具指引段归工具域 `tool-deferred-discovery` 注册（按工具目录清单判断）、附加工作目录归权限域；context-prompt 只留产品前言 / harness / 环境信息。其余段不注册并写明原因 |
| X10 附件可见性 | —— | 已撤回：设计未定义可见内容规则，恢复为只拦空正文 |
| X3 附加工作目录 | 权限域 `prompt_section.rs` | 权限域注册 `additional_working_directories` 段，按 `PromptOpts.session_id` 读会话级目录并渲染；context 不再查询目录，也不再经组装入参传递 |
| 组装入参 | 契约仓 `PromptOpts` | 收敛为 `session_id` + `model`；删除 `tools` / `additional_working_directories` / `mcp_clients` / `cwd` 与 `McpServerConnection`（契约 MR：rit-cac/AgentContracts !146） |

## 第二轮评审返工

1. 撤回自拟的附件可见性规则（设计无出处）。
2. `get_token_details` 不再写「尚未实现」：明细改由业务域回填，context 与 meter 只做空种子与汇总。
3. `context` 不再依赖 `MemoryService`：检索端口与上下文占用无关，探测无意义。
4. `additional_working_directories` 的接入方向改为「权限域自注册段」，见第三轮。

## Non-goals

- 不改 `CategoryOpts`（加提示词与消息序列字段属契约仓变更）。
- 不新增「按会话取记忆内容」端口，不改 memory-management。
- 不实现 `language` / `output_style` / `mcp_instructions` / `scratchpad` / `token_budget` 提示词段。

## rebase 复核（基线 `upstream/master` = `a172aa2de`，`!624 merge feat/event-envelope-notifications into master`）

> 过程说明：先 rebase 到 `origin/master`（`1606f17ca`），随后发现 PR 的目标仓库是 `rit-cac/AgentCore` 且 master 已前进到 `a172aa2de`（`!624`），于是再次 rebase 到 `upstream/master`。下表按最终基线记录。

上一版基线是 `a39448787`，本次 rebase 落后 432 个提交。逐文件复核上游改动后的结论：

| 本单元实现 | 上游是否已实现 | 处置 |
|---|---|---|
| X13 `token_usage` 计入工具定义 | 否。`self_retained.rs` 只把 `date_change` 改成「按会话最后一条日期附件判定」并新增 `main_thread` 门控，`token_usage` 仍是 `get_token(..., &[], ...)` | **保留实现**，按新签名 `list_tools(session_id, None, model)` 适配（目录服务新增代理身份入参） |
| X7/X9 分类与明细口径 | 否。`context_token_meter.rs` 的 `get_token_category` 仍然只实现 `Tools`；`TokenCategory` 仍是 6 个变体，`CategoryOpts` 仍是 `model/tools/cwd` | **保留实现**（`NOTE(provider)` + 记忆端口探测） |
| X10 可见性规则表 | 否。`injection.rs` 只新增了 `STEER` 的去重键特例 | **保留实现**，与 `STEER` 特例共存 |
| P4 `tool_search_guidance` 段 | 否。`context_prompt.rs` 只把日期从 `env_info_simple` / `simple_prompt` 移除（日期改由附件注入） | **保留实现**；日期移除与本次无冲突，测试期望值随上游调整 |
| X3 附加工作目录 | 否。`prompt_opts` 仍恒空 | **保留实现**（保持空表 + `NOTE(provider)`） |
| 历史标注收口 | 否 | **保留实现** |

`!624` 之后 `tests/codeagent_compact_prepare/lifecycle.rs` 与 `tests/support/agent_runtime_events.rs` 已由上游按 `EventEnvelope` 迁移完毕（`envelope_for` / `lifecycle_event`），**我在 `1606f17ca` 上做的同名修复已删除**，改为直接采用上游版本——这是本次唯一「被上游覆盖而删除的实现」。

`!624` 的两处行为变化需要与之共存：

- `report.rs` 的分类/明细失败分支被上游改成 `Err(_) => 0` / `Err(_) => TokenDetails::default()`（注释理由：提供方缺席是持续状态，不逐次记日志）。本次**保留 debug 留痕**（`context_category_unavailable` / `context_token_details_unavailable` + `memory_retrieval` 属性），因为本单元验收要求「不得静默置零」；`/context` 是手动命令，不构成日志噪声。
- `self_retained.rs` 删除了 `log_unimplemented_self_retained` 漏斗，未落地项改记在文档注释的 TODO 列表里；本次以上游结构为准，只在其上补 `token_usage` 的工具清单。

黑盒复验补出的第二个前提：`ContextPlugin` 的 `InjectSpec` 没有声明 `MemoryService`，`run.get::<MemoryService>()` 恒失败，记忆端口探测在运行时永远是 `false`（与「服务真的缺席」无法区分）。已补 `optional::<MemoryService>()`，实测启动无重启/重复注册告警，`memory_retrieval=true`。
- 不把 `skills` / `agents` 分类接到 skill-command / subagent 目录：清单附件归 extension-context，重复实现会形成第二份口径。
