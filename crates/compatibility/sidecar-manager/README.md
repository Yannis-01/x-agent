# sidecar-manager

CodeAgent Core 的 Extension Sidecar 运行时桥。该 crate 实现 JSON-RPC 2.0 / NDJSON 协议、Node 进程传输、插件清单、hook patch 校验与应用、service/call 授权路由、事件 cursor、abort scope、超时和重启策略。

真实 Node 侧通过 `sidecar/agent-plugin-host.mjs` 复用 AgentPluginHost 的 CodeAgent adapter 加载器和 hook diff/patch 逻辑；该入口只做标准 `0.2` 协议边界转换，不修改 AgentPluginHost 或插件源码。

目录归属见 CodeAgent Design PR #4。它现在已作为 workspace member 参与编译和测试，但尚未在 bootstrap 装配层默认挂载。
