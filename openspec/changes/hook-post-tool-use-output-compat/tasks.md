# Tasks

## 1. 契约分出两个替换字段

- [x] `HookResult` / `HookBatchResult` 增加 `updated_mcp_tool_output`。
- [x] `updated_tool_output` 语义收敛为"对所有工具生效"。

## 2. 出参解析不再二选一

- [x] `updatedToolOutput` 与 `updatedMCPToolOutput` 各自解析到对应字段。
- [x] 两者同时出现时都保留。

## 3. 替换作用域与覆盖顺序

- [x] `updatedMCPToolOutput` 只对 MCP 工具生效。
- [x] `updatedToolOutput` 优先于 `updatedMCPToolOutput`。
- [x] 多个 Hook 的替换值后到覆盖，并审计冲突。

## 4. 替换不吞掉工具结果

- [x] 替换只改模型可见文本，结构化产物 / 截断标记 / 错误状态原样保留。
- [x] 认不出的替换形状不再把模型可见输出清空。

## 5. 替换值接受内容块数组

- [x] 替换值可以是内容块数组（`[{"type":"text","text":…}]`），文本块拼成模型可见文本。
- [x] 替换对象里的 `content` 也可以是内容块数组（旧 CodeAgent 的 MCP 产物形状）。

## 6. 入参 `tool_response` 补齐 shell 兼容字段

- [x] `tool_response` 在保留 `content` / `structured` / `truncated` 的同时补 `stdout` /
  `stderr` / `interrupted`，脚本按旧 CodeAgent 与 Claude Code 的写法即可判断命令是否成功。

## 7. 验证

- [x] codec 层测试：两个字段并存不互吞。
- [x] 替换层测试：MCP 门控、优先级、未知形状不清空。
- [x] 替换层测试：内容块数组、对象内内容块数组、`tool_response` 的 shell 兼容字段。
- [x] bootstrap 端到端测试：MCP 工具被替换、普通工具不被替换。
- [x] `cargo test -p codeagent-plugin-hook-management` 全绿。
- [x] `cargo test -p core-bootstrap --test integration declarative_hooks` 全绿。
- [x] `cargo check --workspace --all-targets` 无本次改动引入的错误。
- [x] `python -B scripts/check_test_layout.py` 与 `check_plugin_boundaries.py` 通过。
