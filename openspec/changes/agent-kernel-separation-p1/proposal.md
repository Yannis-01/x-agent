# Proposal

## Why

AgentKernel 的执行循环仍通过旧运行时契约传递产品上下文、直接调用权限服务并投影公开事件。应按 AgentDesign !250 的目标边界实现可独立嵌入的执行内核，并保留提交门、恢复和旧宿主的行为兼容。

## What Changes

- 在契约仓提取无框架依赖的 agent-core-spec；旧路径重导出同一类型。
- 将唯一执行循环迁入 agent-core-kernel；四必需端口为 ModelPort、ToolPort、RunStore、EventSink。
- 权限裁决与审批重接由宿主 ToolPort 承接；产品事件和旧扩展协议由插件壳适配。
- 保留门前恢复校验、旧 fence 拒写、门后未知结果对账和持久事实优先的顺序。
- 以两种 Rust 宿主装配及现有生产回归验收；本轮不交付 Python。
- 重构后检查格式、文档、全目标编译、布局、边界、契约及 CI 内存门禁。

## Capabilities

### New Capabilities

- `kernel/host-port-isolation`: 独立 Rust 内核通过四个通用端口执行，产品适配不进入内核依赖图。

### Modified Capabilities

无；现有执行安全不变量继续由原测试验证。

## Impact

CodeAgentContracts 的纯协议及兼容导出；Core 的独立内核库、现有 agent_kernel 插件壳、权限和事件适配、生产装配及回归。契约仓先形成配套 PR，Core 最终依赖默认分支；本地路径覆盖仅用于联调，不提交开发机路径。不直接合并任何 PR。
