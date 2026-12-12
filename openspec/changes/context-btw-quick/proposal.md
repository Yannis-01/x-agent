# 旁路提问（context-btw）插件

用户在主对话运行中发起旁路提问（`/also`，UI 别名 `/btw`），需要在不打断主对话、不污染主对话历史的前提下，复用主对话的提示前缀缓存快速作答。当前仓内 `context-btw` 只有空实现桩：`ContextBtwApi::run_side_question` 恒返回"未实现"，且没有任何装配点（bootstrap 不挂载、HTTP 端点未注册）。

本次按 `design/function_spec/内核/Core-Context/会话/详细设计-内核-上下文-上下文管理.md`（AR-BTW-01..07、`sr.session-btw.side-question`、`session.side_question` 端点契约）落地该插件：缓存安全前缀复用（含缺失时回退）、进行中消息剥离、双锚定指令、deny-all 工具、不写主对话与缓存、`POST /api/v2/session/{sessionID}/side-question` 端点，以及 bootstrap 挂载与退役顺序。

设计稿要求经 subagent 插件 `runForkedAgent` 发送旁路请求；本仓 subagent 插件没有该入口，本次按用户明确指示**先直连模型服务**（v2 `LlmRuntimeService`）发单轮请求，并记 `TODO(subagent)` 跟进。其余无法在现有契约内表达的部分同样以 TODO 标记，不臆造接口。
