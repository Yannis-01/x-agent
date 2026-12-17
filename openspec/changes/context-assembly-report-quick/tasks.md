# 上下文装配报告接线

## 1. 测试先行（X13 / X10 / P4 / X7）

- [x] 1.1 Write tests：`tests/codeagent_context_attachments/collection.rs` 覆盖工具目录在场（工具定义 token 计入 `Current context usage: 30 tokens.`）与缺席（不产出附件）两种情形，确认 RED。
- [x] 1.4 Write tests：`tests/codeagent_context_prompt/sections.rs` 覆盖工具清单含 `ToolSearch` 时出现 `tool_search_guidance` 段、不含时提示词不变。
- [x] 1.5 Write tests：`tests/codeagent_context/report.rs` 覆盖记忆检索端口在场但无上下文占用口径时 `memory` 分类仍为 0、明细为空。

## 2. 实现（X13）

- [x] 2.1 Implement：`context_attachments/self_retained.rs` 经 `run.service_snapshot::<ToolCatalogService>()` 取目录，`token_usage` 把 `list_tools` 结果交给 `get_token`；目录缺席 / 查询失败各留一条 debug 且不产出附件；插件 InjectSpec 补可选依赖。

## 3. 实现（X10）

- [x] 3.1 撤回自拟规则：设计未定义「可见内容」判定，删除 `VISIBILITY_RULES` 与其用例，`injection.rs` 恢复为只拦空正文。
- [x] 3.2 Write tests + Implement：技能域 `analyze_details.rs` 订阅 `post/context/analyze` 回填 `skill_info`；子代理域同法回填 `agents`；context 侧按明细汇总 `skills` / `memory` 分类。
- [x] 3.3 Update：`PromptOpts` 收敛为 `session_id` + `model`（契约仓 MR !146），context/meter 不再承载跨域取数。
- [x] 3.4 Implement：权限域 `prompt_section.rs` 注册 `additional_working_directories` 段，按会话级目录渲染。

## 4. 实现（P4）

- [x] 4.1 Implement：`context_prompt/context_prompt.rs` 登记 `tool_search_guidance` 段（基于 `PromptOpts.tools` 的工具清单），其余段以 `NOTE(...)` 写明缺失来源。

## 5. 实现（X7 / X9 / X3 / 标注收口）

- [x] 5.1 Implement：`context/report.rs` 记忆检索端口探测 + `NOTE(...)` 收口（分类、明细、自动压缩阈值）。
- [x] 5.2 Implement：`context/mod.rs` 的 meter / 工具目录 `NOTE(...)` 收口与附加工作目录来源说明。

## 6. 验证

- [x] 6.1 Verify：`cargo fmt`、`cargo clippy -p codeagent-plugin-session-management --all-targets`（无新增告警）、`cargo check --workspace --all-targets --locked`。
- [x] 6.2 Verify：`cargo test -p codeagent-plugin-session-management` 全量通过。
- [x] 6.3 Verify：`python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`、`openspec validate context-assembly-report-quick --strict`。
- [x] 6.4 Verify：黑盒跑 `/context`（服务在场）与 `CODEAGENT3_ENABLE_TOKEN_USAGE_ATTACHMENT=1` 的自留项文本，记录命令与结论。
- [x] 6.5 持久化内容清理审查：确认本次无临时脚本、无过期夹具、无被替代文档遗留；黑盒实例的 `tmp/bb-data` 与本次 `CODEAGENT3_BODY_DEBUG` 落盘文件已删除。
