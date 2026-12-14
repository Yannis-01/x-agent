# 模型请求 waterfall hook 任务

## 1. 契约与事件

- [x] 1.1 Write tests：`cac-llm-contracts/tests/event_names.rs` 固定 8 个事件名，验证分片视图往返。
- [x] 1.2 Implement：新增 `cac-llm-contracts` crate，定义 `ModelHookError`、请求快照、分片/块/用量/终态视图与全部事件。
- [x] 1.3 Update：根 `Cargo.toml` 登记 workspace member 与依赖，`cac-llm` 引入契约 crate。

## 2. 派发与适配器接线

- [x] 2.1 Write tests：`cac-llm/tests/unit/https/hooks.rs` 覆盖请求改写、阻止请求、分片/块/用量改写、成功终态改写、失败重试、取消和内核路径。
- [x] 2.2 Implement：`hooks` 模块实现入口登记、请求/分片/终态派发与 `abort`/`error` 归约。
- [x] 2.3 Implement：`https/dispatch.rs` 改为统一尝试循环，结构化与内核路径共用请求前、分片、终态 hook 与 hook 重试。
- [x] 2.4 Implement：`LlmRuntimePlugin` 装配时登记入口并在退役时清除。

## 3. 文档与验证

- [x] 3.1 Update：`docs/model-inference-usage.md` 增加事件表、控制面、重试上限与订阅示例。
- [x] 3.2 Verify：`cargo test -p cac-llm-contracts`、`cargo test -p codeagent-plugin-cac-llm`、`cargo fmt --check`、`cargo clippy` 与 rustdoc 检查。
