# 非侵入式 inspector 与 network 页面

开发者需要在不修改任何现有模型/Provider 插件的前提下，查看 Agent 发出的模型请求上下文、流式思考、正文、工具调用和时间信息。`--inspector <port>` 是本机调试开关：未指定时不监听端口、不订阅事件，也不改变现有启动行为。

本变更把 inspector 宿主与内置 network 页面放进 `session-controller` crate：宿主只监听 `127.0.0.1`，network 页面通过挂载在 inspector 宿主上的页面注册接口提供。数据来源是 Agent Runtime 新增的模型请求前置 Waterfall（`agent-runtime/loop.llm_request_pre_waterfall`）与已有的 `LlmReplyStarted`、`LlmChunkReceived`、`LlmBlockReceived`、`LlmReplyCompleted` 事件；不修改模型传输或 Provider 插件。

请求体是提交编码前的请求投影（系统提示、消息、工具、输出限制），请求头/响应头是事件字段视图，不是 TLS 报文；页面会明确标注数据来源。缓存最近 100 条交互。
