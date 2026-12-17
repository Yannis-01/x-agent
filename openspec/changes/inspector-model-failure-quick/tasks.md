## 1. 模型服务请求尝试采集

- [x] 1.1 Write tests：尝试记录的开始 / 失败 / 成功 / 重试流转、按请求配对、无开始的失败、会话标识缺失与存在、容量共享、清空；模型服务事件经 Cordis Runtime 到达缓存且 waterfall 决策原样返回；页面资源
- [x] 1.2 Implement：`session-controller` 依赖 `cac-llm-contracts`；新增尝试记录、配对、失败详情与视图；两类记录共享容量、合并列表与详情
- [x] 1.3 Implement：订阅 `model-request/started`、`model-request/retried`、`model-request/failed`、`post/model-request`，先记录载荷再原样返回下游决策
- [x] 1.4 Implement：network 页面展示尝试记录：实际方法与路径、带状态码的状态徽标、尝试序号、重试标记、失败详情
- [x] 1.5 Verify：`openspec validate --strict`、`cargo fmt`、`cargo check --all-targets`、`cargo clippy`、session-controller 测试、`check_plugin_boundaries` 与 `check_test_layout`
