## ADDED Requirements

### Requirement: 显式开启的回环 inspector

系统 SHALL 仅在进程以 `--inspector <port>` 启动时创建 inspector 服务；未指定时 MUST NOT 监听任何新端口，也 MUST NOT 订阅模型事件。启用后 MUST 只绑定 `127.0.0.1`，并在插件退役时关闭监听并等待服务任务结束。

#### Scenario: 未开启
- **WHEN** 进程没有 `--inspector`
- **THEN** inspector 配置端口为空，session-controller 不创建监听器、不注册采集监听

#### Scenario: 开启后退役
- **WHEN** 进程以 `--inspector 9876` 启动并随后停止服务
- **THEN** `<port>` 上短暂可访问 inspector 页面，退役后端口关闭

### Requirement: 非侵入式模型交互采集

系统 SHALL 通过 Agent Runtime 的模型请求前置 Waterfall 与 LLM 事件采集交互。请求体 SHALL 是 Waterfall 输出中的请求投影（系统提示、消息、工具、输出限制）；响应 SHALL 拼接 `Thinking`、`Text`、`ToolInput` 增量，并在完整块到达时以完整块为准。缓存 SHALL 保留最近 100 条。

#### Scenario: 一次流式回复
- **WHEN** Agent Runtime 发布模型请求投影并流式返回思考、正文和工具调用
- **THEN** network 页面出现一条记录，包含请求消息、思考、正文、工具调用、开始时间与耗时

#### Scenario: 容量上限
- **WHEN** 累计产生超过 100 条交互
- **THEN** 只保留最近 100 条，最旧记录被淘汰

### Requirement: 网络页面查询与展示

系统 SHALL 提供页面导航、记录列表与详情；详情 MUST 展示请求投影、响应头/响应体、时间与流式事件。请求体、响应体 MUST 支持 JSON 格式化、折叠、复制与查找。页面 MUST 使用增量 DOM 更新，轮询不得重建输入框或详情容器，以免丢失焦点、选择和输入内容。页面 MUST 明确标注请求头/响应头为事件字段视图，不是 TLS 报文。

#### Scenario: 搜索
- **WHEN** 用户在顶部搜索框输入模型名、会话标识或回复正文片段
- **THEN** 列表只显示匹配这些文本的记录

#### Scenario: 流式更新
- **WHEN** 新 chunk 到达且用户正在选择正文或输入查找词
- **THEN** 页面只追加变化文本，不清空列表或重建输入框，选择与输入保持可用
