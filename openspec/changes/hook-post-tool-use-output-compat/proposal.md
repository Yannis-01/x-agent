# Change: 修正声明式 Hook 的 PostToolUse 输出替换语义

## Why

PostToolUse 允许 Hook 用出参替换工具产物。Core 此前把 Claude Code 的
`updatedToolOutput` 与 `updatedMCPToolOutput` 压成一个字段，由此产生四个问题：

1. 两个字段作用域不同（前者对所有工具生效，后者只对 MCP 工具生效），被合并后
   `updatedMCPToolOutput` 会作用到 Bash 等非 MCP 工具上。
2. 两个字段同时出现时，`updatedMCPToolOutput` 被整条丢弃。
3. 多个 Hook 同时给出替换值时先到先得，与旧 CodeAgent 的后到覆盖、以及 Core 自身
   `updatedInput` 的后到覆盖语义都相反。
4. 替换值按 Core 自造的 `{content, structured, truncated, isError}` 信封解释；认不出的
   形状会把文本结果清空，模型只看到空串，等于吞掉工具结果。
5. 替换值只认字符串和对象，不认 Claude Code 与旧 CodeAgent 都用的内容块数组，MCP 工具
   按这种形状给出替换值时不生效。
6. PostToolUse 的入参 `tool_response` 只有 `{content, structured, truncated}`，脚本按旧
   CodeAgent 与 Claude Code 的写法读 `stdout` / `stderr` / `interrupted` 时读不到值。

## What Changes

- `updatedToolOutput` 与 `updatedMCPToolOutput` 分开保留，各自保留作用域。
- `updatedMCPToolOutput` 只对 MCP 工具生效；`updatedToolOutput` 对所有工具生效，两者
  同时出现时用 `updatedToolOutput`（Claude Code 明确建议优先使用它）。
- 多个 Hook 的替换值后到覆盖，并审计冲突。
- 替换只改模型可见的输出：工具已执行完的结构化产物、截断标记和错误状态原样保留；
  任何形状的替换值都不会把模型可见输出清空。
- 替换值接受内容块数组，文本块拼成模型可见文本。
- PostToolUse 的 `tool_response` 补 `stdout` / `stderr` / `interrupted`。

## Capabilities

### New Capabilities

- `hook-post-tool-use-output-compat`：PostToolUse 的工具产物替换语义对齐 Claude Code
  与旧 CodeAgent。

### Modified Capabilities

无。

## Impact

- `hook-management-contracts`：`HookResult` / `HookBatchResult` 新增
  `updated_mcp_tool_output` 字段。
- `hook-management`：出参解析、聚合与替换应用逻辑。
- 不改 Hook settings 配置格式，不改工具运行时契约，不改其他 crate 的行为。
