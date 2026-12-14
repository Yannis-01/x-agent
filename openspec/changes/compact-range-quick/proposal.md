# 区间压缩（compact-range）插件

仓内 `compact-range` 只有空壳：契约 `CompactRangeService` 是没有任何 API 的标记服务，业务目录
`codeagent/compact_range/mod.rs` 只有一句导出注释，bootstrap 也没有挂载点。本次按
`design/function_spec/内核/Core-Context/会话/详细设计-内核-上下文-上下文管理-压缩.md`
（`sr.tool-compact-range.compress_and_project`、`sr.tool-compact-range.message_id_lifecycle`、
AR-RNG-01..06 / AR-RNG-ID01..04）落地该插件：

1. **消息 id**：per-session 引用状态把消息标识映射为 `msg-N`；`context` 把
   `Message` 转成 `AdapterMessage` 后经消息适配器 hook 调用登记方，`compact-range` 在该 hook 里
   把 `<message-id>msg-N</message-id>` 拼到消息尾部，并进入模型请求。
2. **区间压缩**：注册 `range-compress` 工具；模型给出区间与摘要后，插件直接在会话里写入替换
   消息（`SessionApi::replace_message` 的 `replace` op），而不是在每次模型请求时按 tool_use
   重新演算。支持一次调用多个不重叠区间，修订冲突自动重读重试。
3. **可见性与引导**：`compressRangeEnabled` 进程开关（默认关）同时门控 id 标签、guidance 段与
   工具（用户设置 `compressRangeEnabled` 与进程级环境开关任一开启即生效）；开启时向
   `context-prompt` 注册系统提示词说明段。

## 架构约束

- **`context` 不依赖 `compact-range`**：消息适配器 slot 定义在本地契约仓
  `crates/core/contracts/context-management-contracts`（`context::message_adapter`），`context`
  实现登记表并发布 `MessageAdapterService`，`compact-range` 只依赖该契约做反向注册。
- 会话生命周期（创建 / 恢复 / 关闭）经 `session` 事件订阅驱动引用状态的 rebuild/reset；
  系统提示词 guidance 经 `ContextPromptService::register_section` 注册；工具经
  `ToolRuntimeService::register` 注册。全部是反向注册或事件订阅。

## 与设计稿的取舍

- 设计稿的发送前投影（订阅 `agentloop.turn_end`、每次请求扫描 tool_use）改为**一次写入替换
  消息**（用户明确要求），因此不需要 stale usage 清理与投影期 `<hide>` 改写。
- `msg-N` 标签只在请求组装时派生、不落盘：会话重载后按当前消息顺序重建映射（已有标签保持不变），
  因此不需要转录迁移；原始消息标识仍可作为工具端点的兼容输入。
- PostToolUse 改写 tool_use 参数在本仓没有入口（只支持 `updatedToolOutput`），就地写
  `TODO(compact-range)`。
- 设置项 `compressRangeEnabled` 登记进会话插件拥有的配置目录（默认 false），挂载时读取一次；
  进程级 `CODEAGENT3_COMPRESS_RANGE` / `DISABLE_COMPRESS_RANGE` 仍作为联调覆写。
