## 1. AgentKernel 架构边界重构

文件: 契约仓 `agent-core-spec`、`core-contracts`、`agent-runtime-contracts`；`crates/common/agent-core-kernel`；`agent-kernel/src/plugin/kernel_adapters`；`agent-kernel/src/loop/kernel.rs`；清单及验收测试。

- [x] 1.1 验证纯协议的旧路径类型身份、序列化及依赖边界 — anchor: 契约仓 `agent-core-spec/tests`。
- [x] 1.2 提取纯协议并保留兼容导出 — anchor: `agent-core-spec/src/agent_kernel` ← 原 `core-contracts/src/agent_kernel` 与 `agent-runtime-contracts/src/agent_kernel`。
- [x] 1.3 迁移唯一循环及纯摘要库 — anchor: `agent-core-kernel/src/loop/driver.rs::LoopDriver` ← 原 `agent-kernel/src/loop/driver.rs::LoopDriver`。
- [x] 1.4 实现宿主授权、持久事件和旧扩展转接 — anchor: `plugin/kernel_adapters` ← 原 `LoopDriver::decide_or_approve`、`publish`、`lifecycle_hook`。
- [x] 1.5 验证无产品上下文宿主、真实持久恢复及门前/门后故障；保持旧扩展差分行为 — anchor: `tests`，参照 design.md Test Design。
- [ ] 1.6 更新清单及默认分支契约依赖，提交配套契约 PR 与 !454；不合并 — anchor: `Cargo.toml` / `Cargo.lock`。
- [ ] 1.7 完成最终清理、格式、文档、全目标编译、布局、边界、契约和 CI 内存检查；只有实测通过才记录为通过 — anchor: `bot-gate.toml` / `.ci/ci.yml`。

## 2. 发布依赖与后续协议迁移（未交付）

- [ ] 2.1 配套 AgentContracts !119 经评审进入默认分支后，更新 Core Git 锁定；禁止提交本机路径覆盖。
- [ ] 2.2 完整目标 v1：ConversationId 与输入块接纳、RunIntent、强类型字符串计数器、Active/Waiting 原因及 AuthorizationEnvelope；需要显式兼容迁移，当前保持旧序列化。
- [ ] 2.3 门前执行令牌无法恢复时持久记录明确等待/重新审批，而非直接 Failed；恢复主体重新认证与答复权限校验。
- [ ] 2.4 Linux CI 重跑全仓差量门禁与真实进程 PSS；Windows 本机结果不能替代该验收。

当前验证：纯协议兼容 3 项通过；拆出存储后的内核 210 项通过；修复审批答复持久化及可见状态后生产 E2E/Facade 28 项通过；原生嵌入与插件装配共享夹具 11 项通过；策略审批重接 31 项通过。后续代码变化继续跑相应最终检查。Core 全工作区全目标编译、文档生成、静态边界、布局和 BotMetric 基线比较已跑；本地使用忽略的契约覆盖，不代表普通 CI 已通过。配套契约提交 3f42d72，PR !119。
