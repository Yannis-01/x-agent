## Purpose

规定权限规则如何从配置字符串变成判断结果，使内置安全规则和用户规则按确定的顺序决定一次工具调用是被允许、拒绝还是需要询问。

## ADDED Requirements

### Requirement: Rule evaluation order

权限规则判断 SHALL 按 design.md D2-3 规定的顺序得出结果。

#### Scenario: Rule evaluation order
- **WHEN** 本次调用分别只命中内置拒绝、用户拒绝、内置询问、用户询问、用户允许中的一种，或均未命中
- **THEN** 按 D2-3 得到对应结果

#### Scenario: Builtin ask overridden
- **WHEN** 内置询问规则命中，且当前模式或用户内容级允许规则满足覆盖条件
- **THEN** 按 D2-3 继续判断；工具级通配允许不构成覆盖

#### Scenario: Builtin deny not overridden
- **WHEN** 内置拒绝规则命中，同时存在用户允许规则
- **THEN** 结果为拒绝

### Requirement: Rule syntax and matching

规则字符串 SHALL 按 design.md D2-2 解析和匹配。

#### Scenario: Tool-level allow blocked
- **WHEN** 用户只配置了 Bash 或 PowerShell 的工具级允许规则
- **THEN** 该规则不放行任何调用

#### Scenario: Command preprocessing
- **WHEN** 命令带有环境变量前缀、PowerShell 参数缩写、大小写差异或由多个子命令组成
- **THEN** 预处理后各子命令分别参与匹配，字符串参数里的 cmd 调用不按命令位置处理

#### Scenario: Cmd invocation detection
- **WHEN** 命令在命令位置调用 cmd，包括嵌套在其他命令解释器里的调用；或 cmd 只出现在文字里
- **THEN** 前者被拒绝，后者不因此被拒绝

#### Scenario: Virtual rule by name
- **WHEN** 用户为外部目录读写或点文件配置了虚拟规则
- **THEN** 按虚拟规则名称匹配并得到对应结果