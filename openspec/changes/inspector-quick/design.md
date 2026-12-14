# 设计

## 开关与装配

- bootstrap 解析 `--inspector <port>`，在 `builtin_runtime::initialize` 中发布 `codeagent.inspector.config`（`InspectorConfigService`，`Option<u16>`）。
- `session-controller` 把它声明为可选注入；端口为空时 `inspector::mount` 立即返回，不创建监听器、不注册事件监听。
- 端口非空时，在同一插件代次内启动一个独立 axum 服务，只绑定 `127.0.0.1`；插件退役时通过 `ctx.defer` 触发 graceful shutdown 并等待任务结束。

## 采集

- `LoopLlmRequestPreWaterfall`（`agent-runtime/loop.llm_request_pre_waterfall`）的 around 监听在链路末端取最终请求投影：request id、来源、模型、系统提示、消息、工具和输出限制。
- `LlmReplyStartedEvent`：补齐 provider、model、mode、message id、回复开始时间。
- `LlmChunkReceivedEvent`：按 `part_id`、`Thinking` / `Text` / `ToolInput` 累积流式增量。
- `LlmBlockReceivedEvent`：记录完整内容块；工具块带 `call_id`、工具名和结构化 `input`。
- `LlmReplyCompletedEvent`：写入 completed / abandoned / failed 与耗时。
- 缓存 `Mutex<VecDeque<Record>>` 容量 100；单条请求/响应内容上限 512 KiB，超出标记截断。

## HTTP 与页面

- `GET /`：页面导航壳。
- `GET /api/pages`：已注册页面列表。
- `GET /pages/<id>`：页面 HTML。
- `GET /api/pages/network/records?q=<text>&limit=<n>`：按 URL、会话、请求体、思考、正文、工具调用做服务端全文匹配，返回摘要。
- `GET /api/pages/network/records/<id>`：请求头/请求体、响应头/响应体、pretty 视图、流式事件与时间。
- `POST /api/pages/network/clear`：清空缓存。
- 页面原生 DOM 增量更新：列表按 id 复用节点，流式文本只追加，输入框与详情页容器不重建，避免轮询导致无法框选或输入。
- 详情页码支持 JSON 折叠、复制、正文内查找；响应体在流式结束后渲染，避免持续重排。

## 不变量

- 未指定 `--inspector` 时零监听、零订阅。
- 不修改 model-providers、cac-llm、model-access 或其它现有插件。
- 页面只绑定回环地址；不引入外部前端资源。
