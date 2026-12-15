## 1. 契约与 pre 前置

- [x] 1.1 Write tests：pre mapper 改 tools/messages 进入装配、Return 短路、无订阅方/分发失败 fail-open；option 六字段、override+append 顺序、不残留、post 最终覆盖
- [x] 1.2 Contracts：CodeAgentContracts 新增 `RequestContextOption`；`PreContextPayload` 加 `revision`、`messages` 改为原始会话消息；`PreContextDecision` 改为 `Continue` / `Return`；`get_request_context` 追加 `option` 参数与文档
- [x] 1.3 Implement：`request_context` 新流程（pre → option → 装配 → post）、`base_request` 改造、`decide` 终端接收载荷、pre 的 `Return` 与 fail-open
- [x] 1.4 Implement：`agent-runtime` / `context_btw` / `compact` 调用点补 `None`；`session-controller`、`execution-plans`、`agent-runtime`、`bootstrap` 测试假实现补参数；`execution-plans` 的 `PreContextDecision` 构造迁移
- [x] 1.5 Verify：`openspec validate --strict`、fmt、workspace check、clippy 无新增、session-management 全量测试、目标 crate 测试、`check_plugin_boundaries` / `check_test_layout`
