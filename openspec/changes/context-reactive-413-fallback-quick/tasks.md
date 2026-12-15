# 响应式压缩：先裁剪历史工具结果再压缩，压缩不动当前轮

## 1. 恢复成功的错误不下发（agent-runtime）

- [x] 1.1 `public_events.rs::session_error`：运行结果为 `Completed` 时返回 `None`。
- [x] 1.2 单元测试：完成的运行带上下文超限错误时不发布 `session.error`；失败的运行照常发布。

## 2. 超限恢复用的工具结果落盘（context-persist）

- [x] 2.1 `turn.rs::persist_for_recovery(session_id, before, keep_recent)`：从旧到新落盘尚未落盘
  的工具结果，跳过已落盘与过短的结果；`before` 之前、最近 `keep_recent` 组以外的消息参与。
- [x] 2.2 单元测试 `tests/unit/codeagent/context_persist/turn.rs`（7 个，使用真实会话媒体服务）：
  当前轮以前优先、幂等、范围与保护组数、过短结果不落盘、落盘后只留预览与路径、媒体服务缺席。

## 3. 压缩范围与恢复顺序（compact-reactive）

- [x] 3.1 `footprint.rs`：会话规模 `Footprint`、压缩产物识别、当前轮起点 `current_turn`
  （最后一条用户消息）；删除整段消息的机械裁剪。
- [x] 3.2 `reactive.rs::compact`：压缩请求带 `direction=UpTo` 与当前轮起点的标识。
- [x] 3.3 `reactive.rs::on_loop_continuation`：先落盘当前轮以前的历史工具结果，再压缩；提交且
  会话变小以 `reactive_compact_retry` 重试，没有变小记为停滞；失败或已停滞时继续落盘当前轮里
  较早的结果（最近 2 组保留），有结果落盘才以 `reactive_compact_fallback` 重试，否则返回
  `None`；中止不继续落盘。
- [x] 3.4 适配层：`inject` 增加可选的 `SessionMediaService`，用会话服务与媒体服务构造
  `ContextPersist` 传给 `CompactReactive`。
- [x] 3.5 `state.rs`：失败序列状态只保留压缩停滞标记与处理中标记。
- [x] 3.6 `detect.rs`：只认 `ContextLimitExceeded`，文档写明上游 413 的归类由模型侧负责。

## 4. 测试与验证

- [x] 4.1 单元测试 `tests/unit/codeagent/compact_reactive/footprint.rs`（5 个）与
  `tests/unit/codeagent/compact_reactive/state.rs`（6 个）。
- [x] 4.2 集成测试 `tests/codeagent_compact_reactive.rs`（26 个）：假压缩按范围提交，覆盖压缩
  范围只到当前轮以前、先落盘再压缩、当前轮原样保留、压缩失败后继续落盘、媒体服务缺席、
  中止不落盘当前轮、压缩停滞，以及失败序列的生命周期与手动压缩接管。
- [x] 4.3 rustfmt 与 `cargo clippy -p codeagent-plugin-session-management --all-targets --locked`、
  `cargo clippy -p codeagent-plugin-agent-runtime --all-targets --locked` 无新增问题；
  `python -B scripts/check_test_layout.py` 通过；`cargo check --workspace --all-targets --locked`
  被 `codeagent-sdk` 缺少生成文件 `clients/agent-client-sdk/rust/src/gen/mod.rs` 阻塞（环境既有
  问题，与本次改动无关）。
- [x] 4.4 黑盒（重建 Core + llm-mock，开启请求落盘）：会话已有一次问答时，第二问超限 → 落盘 →
  压缩 → 重试；重试请求包含用户第二问的原文、之前的历史被摘要替换；再次超限 → 再压缩 →
  正常回答，前端只收到 `session.completed`、没有 `session.error`。第二问持续超限时摘要请求
  也超限，压缩失败后没有可落盘的结果，只下发一次超限错误。
