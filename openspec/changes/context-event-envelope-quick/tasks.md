## 1. 契约仓：外部 5 个事件

- [x] 1.1 在 CodeAgentContracts 基于 `d25c69d` 开分支：`SessionCreatedPayload`、`SessionStateRestoredPayload`、`SessionClosedPayload`、`SessionDeletedPayload`、`MessageCreatedPayload` 去掉 `session_id`；对应 5 个事件 `NAME` 加前缀、`Args = EventEnvelope<T>`；新增 `core-domain-events` 依赖；修正契约仓内引用
- [x] 1.2 契约仓运行 fmt、check、clippy、测试，提交并推送分支、创建 PR

## 2. Core 契约

- [x] 2.1 Write tests：`context-management-contracts/tests/event_names.rs` 断言 27 个通知事件的新名称与 `Args = EventEnvelope<T>`、8 个 waterfall 事件的新名称与原 `Args`；`SessionEventEnvelope::session_id` 已填与未填两种取值
- [x] 2.2 Implement：新增 `event_envelope` 模块（`SessionEventEnvelope`、再导出 `EventEnvelope`）；19 个本仓通知事件改名、`Args = EventEnvelope<T>`、载荷去 `session_id`，新增 `MetaChangeAppliedPayload`；8 个 waterfall 事件改名；更新契约内引用与文档注释

## 3. Core 插件与订阅方

- [x] 3.1 Implement 发布方：新增 `codeagent::event_envelope` 组装辅助；`compact`、`compact_auto`、`compact_reactive`、`context/usage` 发射点与 `SessionEventSink`、`MetaEventPort`、`RevertEventPort` 端口签名；`session`、`file_backup`、`session_meta`、`session_meta_cwd`、`session_revert`、`session_worktree`、`context_loopdetect` 适配器按外层发布与订阅；`public_events.rs` 投影改读外层
- [x] 3.2 更新 `session-management` 测试：事件发布用例改用外层，记录型假件按新端口签名断言会话与属性；新增外层携带会话与来源的用例
- [x] 3.3 更新订阅方：`workspace-management`、`hook-management`、`permission`、`ecosystem-compatibility`、`task-jobs`、`model-selection`、`agent-runtime`、`agent-coordination`、`bootstrap` 的监听器与测试改读外层会话与 `properties`

## 4. 集成验证

- [x] 4.1 `Cargo.lock` 中 CodeAgentContracts 包指向契约仓新提交；运行 `cargo check --workspace --all-targets --locked`、fmt、clippy、受影响 crate 测试、`check_plugin_boundaries.py` 与 `check_test_layout.py`，确认无新增告警
- [x] 4.2 审查持久化内容：清理临时脚本与产物，确认无遗留
