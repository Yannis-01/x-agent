# 任务

## 1. 开关与装配

- [x] 1.1 bootstrap 解析 `--inspector <port>`（支持 `codeagent serve --inspector` 和原生产启动），发布 `InspectorConfigService`。
- [x] 1.2 `session-controller` 可选注入配置服务；未开启时零行为变化。

## 2. inspector 宿主与 network 页面

- [x] 2.1 回环 axum 宿主、页面注册表、页面 HTML 与 JSON API 分发、退役 graceful shutdown。
- [x] 2.2 订阅模型请求前置 Waterfall 与 LLM 生命周期事件，缓存 100 条，单条 512 KiB 截断。
- [x] 2.3 请求投影、思考、正文、工具调用、时间与 pretty 组装。
- [x] 2.4 页面 UI：增量 DOM、JSON 折叠/复制/查找、流式追加、自动刷新、清空。

## 3. 验证

- [x] 3.1 单元测试：pretty 组装、缓存容量/搜索/失败状态、真实回环页面与 API、Waterfall/事件监听。
- [x] 3.2 `cargo check`、`cargo test`、rustfmt、clippy、`openspec validate --strict`，以及真实模型 `prompt_async` 黑盒验证。
