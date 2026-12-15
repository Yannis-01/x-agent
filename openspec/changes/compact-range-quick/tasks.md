# 区间压缩插件任务

## 1. 契约与消息适配器 hook

- [x] 1.1 本地契约 `context::message_adapter`：`MessageAdapter` / `MessageAdapterRegistration` /
  `MessageAdapterService`。
- [x] 1.2 `context`：登记表实现（同名覆盖）、成对转换后求值、`Context::register_message_adapter`。
- [x] 1.3 `ContextPlugin` 创建并发布 `MessageAdapterService`，`compact-range` 反向注册。

## 2. 消息 id 与 guidance

- [x] 2.1 per-session `msg-N` 引用状态（assign / resolve / rebuild / remove）。
- [x] 2.2 `<message-id>msg-N</message-id>` 注入适配器（幂等、user/assistant、无正文块分支）。
- [x] 2.3 会话创建 / 恢复 / 关闭事件订阅驱动 rebuild / reset。
- [x] 2.4 guidance 段注册（`context-prompt::register_section`，退役注销）。

## 3. range-compress 工具

- [x] 3.1 工具定义与输入 schema（多区间 + 可选 topic）。
- [x] 3.2 端点解析（`msg-N` 优先、原始标识兜底）与校验（存在 / 顺序 / 不重叠 / 不吞本轮调用 /
  tool 配对）。
- [x] 3.3 按起点倒序提交替换消息，回执修订推进；修订冲突重读重试（3 次）。
- [x] 3.4 子 agent 拒绝（继承树根节点不是当前节点）。
- [ ] 3.5 PostToolUse 改写 tool_use 参数为 `<hide>`——本仓 PostToolUse 只支持
  `updatedToolOutput`，没有改写已落盘 tool_use 的入口；已在 `compress.rs` 标
  `TODO(compact-range)`。

## 4. 装配与验证

- [x] 4.1 `compressRangeEnabled` 设置项（默认 false，只覆盖 `Default` 状态）+ 经环境服务声明的
  进程开关三态（`Enabled` / `Disabled` / `Default`，杀开关优先），门控标签 / guidance / 工具；
  bootstrap 用 `CompactRangeConfig::from_env().with_tool_scope(...)` 挂载。
- [x] 4.2 测试：配置开关（env）、引用状态、标签幂等与分支、区间校验 / 多区间 / 重试 /
  子 agent、端到端标签与 guidance、真实工具运行时注册与调用、关闭即不可见。
- [x] 4.3 黑盒（真实插件栈 + 真实模型请求）：会话恢复后 msg-N 重新编号、整段压缩前后
  msg-N 正确性、回退后 msg-N 正确性、区间压缩后下一轮请求以摘要替换原消息。
- [x] 4.4 Verify：`openspec validate --strict`、fmt、clippy、受影响 crate 全量测试、
  布局与边界脚本；`cargo check --workspace --all-targets --locked` 受本检出缺失
  `clients/agent-client-sdk/rust/src/gen` 生成物阻塞（与本改动无关）。
- [x] 4.5 黑盒验证：真实工具运行时 + 真实会话/转录插件栈 + 真实模型请求的端到端用例通过。
- [x] 4.6 创建 PR（黑盒验证通过后执行）。
