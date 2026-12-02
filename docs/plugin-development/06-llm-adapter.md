# 06 · 开发模型适配器

从 [`codeagent-plugin-agent-runtime-v2` 的 `v1::agent_loop`](../../crates/core/plugins/execution-and-scheduling/agent-runtime-v2/src/v1/agent_loop) 的 `KernelModelProvider`、`KernelModelRequest` 和 `ModelReply` 入手。进程内适配可以沿用 [`LoopbackModelProvider`](../../crates/core/plugins/model-management/model-providers/src/lib.rs) 的职责划分：把宿主请求编码给模型，将结果与错误转换成宿主契约，最后通过模型插件适配入口交给应用选择。独立分发的 Provider 则按 Worker 契约开发，而不是直接实现 Rust trait 给服务端加载。

验证顺序：先用本地固定响应测试请求映射与输出解析，再验证超时、取消、用量统计和错误分类，最后验证生产选路。不要将凭据或原始请求内容带进错误文本。仓库中的 [loopback 测试](../../crates/core/plugins/model-management/model-providers/tests/loopback.rs) 和 [streaming 测试](../../crates/core/plugins/model-management/model-providers/tests/streaming.rs) 是起点。

## 动手：从一次可重复的模型调用开始

1. 用固定的用户消息和固定响应作为夹具，不接入真实模型或线上凭据。请求侧只编码宿主给的消息、预算以及允许的工具；响应侧区分正常文本、工具请求和错误，不把解析失败伪装成成功文本。
2. 在 Provider 实现里把整次 I/O 放进调用上下文的 deadline 与取消约束中。先覆盖正常响应，再用延迟响应测超时，用主动取消测提前退出，用损坏响应测错误转换。流式输出还要检查结束与统计，不要提前报告完成。
3. 在仓库根目录运行现有回环与流式测试作为基线：

```sh
cargo test --locked -p codeagent-plugin-model-providers --test loopback --test streaming
```

验收看三项：夹具消息被正确映射，正常响应得到预期内容，失败不会泄露令牌或用户消息。通过适配器单测仍不代表它已进入服务端选路。
