## 1. 计量与锚点

- [x] 1.1 Add tests：token meter 集成测试覆盖摘要锚点、尾部锚点修正、新回复不叠加旧修正、`usageAnchorOnly`
- [x] 1.2 Implement：`anchors.rs` 识别 `usageAnchor`/`usageDelta`/`usageDeltaUntil`/`usageAnchorOnly`，`get_last_api_usage` 与 `get_token` 计入压缩记录
- [x] 1.3 Add tests + Implement：新增 `replacement.rs` 混合记账策略（全量 static+output、区间尾部修正或摘要锚点，取估算量小的一侧）

## 2. 会话元数据与摘要用量

- [x] 2.1 Add tests + Implement：新增 `codeagent/session_meta_usage` 组件，首轮写入 `(session-meta-usage, static_usage) = input + cache - estimate(prompt)`
- [x] 2.2 Add plugin + bootstrap：新增 `SessionMetaUsagePlugin` 并挂载 `codeagent.session-meta-usage`
- [x] 2.3 Add tests + Implement：`CompactEngine::compact`/`CompactApi::generate_summary` 返回 `CompactSummary { text, output_tokens }`，`compact_llm` 累计 pass 1 与 pass 2 输出 token 直接随返回值传递，`CompactionResult.summary_output_tokens` 透传，移除进程内侧通道

## 3. 压缩与区间压缩接入

- [x] 3.1 Add tests + Implement：compact 候选在 post/compact 前记账并填充三个计数字段，override 结果重算；`CompactionCommitted.pre_tokens` 复用 `pre`
- [x] 3.2 Implement：`range-compress` 为替换摘要消息写入同样的 usage 锚点/修正量 meta
- [x] 3.3 Add tests：compact 集成测试断言 PostCompactPayload.candidate 计数与摘要锚点落库
- [x] 3.4 黑盒验证：启动真实 `codeagent` 二进制（`--data-dir` 隔离）并对真实模型 `volc-test/baidu/deepseek-v4.1-flash` 执行两轮对话、全量压缩与 `up_to` 区间压缩；核对 `static_usage` 元数据、摘要消息 `usageAnchor`/`usageDelta` 落盘与 `/context` 读数；修复首轮流式 thinking 拆分导致 `static_usage` 不写入的问题

## 4. 验证

- [x] 4.1 运行 token meter/compact/compact_llm/session_meta_usage 相关测试、受影响 crate clippy、`check_test_layout.py`、`check_plugin_boundaries.py`
- [x] 4.2 审查持久化内容：无临时脚本/测试输出遗留，未新增需清理的持久化内容
