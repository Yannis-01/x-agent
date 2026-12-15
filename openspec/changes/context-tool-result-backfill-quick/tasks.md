## 1. 回填实现

- [x] 1.1 Implement：新增 `codeagent/context/tool_result_backfill.rs`，倒序识别未配对 `ToolUse`，正序插入 `Role::User` 的 `ToolResult` 消息，内容 `tool result lost`、`is_error: Some(true)`
- [x] 1.2 Implement：`base_request` 在 `apply_message_option` 之后调用回填，只改本次请求的消息副本
- [x] 1.3 Implement：新增 `codeagent/context/tool_phase.rs`，订阅 `LoopStageEvent` 的 `Before/After(ToolExecution)`，登记/清除在途调用标识
- [x] 1.4 Implement：组装请求时移除在途调用（含子代理继承的父会话调用）；旁路提问截断末尾未配对工具交换作为兜底

## 2. 测试

- [x] 2.1 Write tests：请求组装覆盖缺失结果、完整配对、在途调用、多个调用、重复标识
- [x] 2.2 Update：`session_compact_range_blackbox.rs` 的未配对调用断言改为 `tool result lost`
- [x] 2.3 Write tests：阶段事件驱动在途调用移除、只移除当前批次、执行结束后恢复回填、旁路截断兜底
- [x] 2.4 Write tests：黑盒覆盖正常多轮对话与真实工具执行，确认没有凭空产生的 `ToolResult`、真实结果不被 `tool result lost` 替换

## 3. 验证与提交

- [x] 3.1 Verify：`cargo fmt`、`cargo check -p codeagent-plugin-session-management --all-targets`、`cargo clippy -p codeagent-plugin-session-management --all-targets`（改动文件无新增告警）
- [x] 3.2 Verify：`cargo test -p codeagent-plugin-session-management` 与黑盒用例通过
- [x] 3.3 Verify：`openspec validate context-tool-result-backfill-quick --strict`
- [x] 3.4 Ship：按模板提交
- [x] 3.5 Create PR：`!548`
