## 1. 模型请求记录

文件: cac-llm、cac-llm-contracts、model-custom、bootstrap、Cargo.lock、docs/model-inference-usage.md

- [x] 1.1 写测试 ut_switch、ut_limits_and_rotation、ut_fail_open、sdv_session_records、sdv_attempts — anchor: cac-llm/tests
- [x] 1.2 实现插件、队列、gzip、投影与回放基线 — anchor: cac-llm/src/plugin/request_log.rs::apply
- [x] 1.3 实现分发、HTTP、重试与中断观测 — anchor: cac-llm/src/inference.rs::stream_route
- [x] 1.4 挂载、更新使用说明，验证运行时 — anchor: bootstrap/src/service/runtime_plugins.rs
- [x] 1.5 按模型域契约连接调用方与写入插件，接入调度器已绑定的 Turn并统计后台写入失败 — anchor: cac-llm-contracts/src/services.rs::RequestLog
