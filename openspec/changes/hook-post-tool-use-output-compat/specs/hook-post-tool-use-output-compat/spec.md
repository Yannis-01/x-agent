# Spec: hook-post-tool-use-output-compat

## Purpose

PostToolUse 的工具产物替换对齐 Claude Code 与旧 CodeAgent：两个替换字段各守作用域，
替换只改模型可见输出，不吞掉工具结果。

## ADDED Requirements

### Requirement: Output replacement fields keep their scopes

Hook 出参解析 SHALL 把 `hookSpecificOutput.updatedToolOutput` 解析为对所有工具生效的替换值，
把 `hookSpecificOutput.updatedMCPToolOutput` 解析为只对 MCP 工具生效的替换值；两个字段同时
出现时 SHALL 都保留，不得互相覆盖。

#### Scenario: Both replacement fields survive parsing
- **WHEN** 一个 PostToolUse Hook 同时返回 `updatedToolOutput` 与 `updatedMCPToolOutput`
- **THEN** 两个替换值分别保留在各自字段中

### Requirement: MCP scoped replacement only affects MCP tools

替换应用 SHALL 只让 `updatedMCPToolOutput` 作用于 MCP 工具；非 MCP 工具 SHALL 不受该字段影响。
`updatedToolOutput` 存在时 SHALL 优先于 `updatedMCPToolOutput` 生效。

#### Scenario: MCP scoped replacement is ignored for other tools
- **WHEN** 一个非 MCP 工具的 PostToolUse Hook 只返回 `updatedMCPToolOutput`
- **THEN** 该工具的输出保持原样

#### Scenario: General replacement wins over the MCP scoped one
- **WHEN** 一个 MCP 工具的 PostToolUse Hook 同时返回两个替换字段
- **THEN** 生效的是 `updatedToolOutput`

### Requirement: Later hooks win the replacement

多个 Hook 给出同一个替换字段时 SHALL 由后完成的 Hook 覆盖，并记录冲突诊断。

#### Scenario: The later hook decides the replacement
- **WHEN** 两个 PostToolUse Hook 都返回 `updatedToolOutput`
- **THEN** 生效的是后完成的那个 Hook 的值

### Requirement: Replacement never blanks the model visible output

替换 SHALL 只改模型可见的输出文本；工具已执行完的结构化产物、截断标记与错误状态在替换值
未显式给出时 SHALL 原样保留。替换值的形状无法识别时 SHALL 仍让模型看到替换内容，SHALL NOT
把模型可见输出清空，并 SHALL 记录 `hook.output_shape_unknown` 告警。

#### Scenario: Unknown replacement shape stays visible
- **WHEN** 一个 PostToolUse Hook 返回无法识别的替换形状
- **THEN** 模型可见输出是该替换内容，而不是空串

#### Scenario: Structured output survives the replacement
- **WHEN** 一个 PostToolUse Hook 只返回 `updatedToolOutput` 的文本部分
- **THEN** 工具原结构化产物、截断标记与错误状态保持不变

### Requirement: Replacement accepts content block arrays

替换值 SHALL 接受内容块数组（`[{"type":"text","text":…}]`）：数组中的文本块 SHALL 拼成
模型可见文本。替换对象里的 `content` SHALL 同样接受内容块数组。

#### Scenario: Content block array becomes visible text
- **WHEN** 一个 PostToolUse Hook 用内容块数组替换 MCP 工具的输出
- **THEN** 模型可见输出是这些文本块拼成的文本

### Requirement: Tool response carries the shell compatible fields

PostToolUse 的 `tool_response` SHALL 在保留 `content` / `structured` / `truncated` 的同时
给出 `stdout` / `stderr` / `interrupted`：命令类工具取结构化产物里的真实标准输出与标准
错误，其他工具用模型可见文本充当标准输出。

#### Scenario: A script reads the command output the old way
- **WHEN** 一个 PostToolUse Hook 读取 `tool_response.stdout` 判断命令是否成功
- **THEN** 该字段是工具的真实标准输出，而不是空值
