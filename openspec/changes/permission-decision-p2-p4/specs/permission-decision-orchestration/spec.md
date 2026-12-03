## Purpose

规定一次工具调用如何经过系统白名单、权限规则、权限模式和路径安全检查得到最终的三态结果，使各层按固定顺序协作并保持独立。

## ADDED Requirements

### Requirement: Mode decisions

每种权限模式 SHALL 按 design.md D3-2 根据规则判断结果做出决策。

#### Scenario: Mode decisions
- **WHEN** 六种权限模式分别收到拒绝、允许、询问三种规则判断结果
- **THEN** 结果符合 D3-2 的表

#### Scenario: Auto classifier unavailable
- **WHEN** auto 模式需要分类而分类器不可用
- **THEN** 只读操作允许，写操作拒绝

### Requirement: System whitelist

系统白名单 SHALL 按 design.md D3-3 检查并优先于其他判断。

#### Scenario: Whitelist hit and miss
- **WHEN** 文件路径命中或不命中白名单中的某一项
- **THEN** 命中适用项时直接允许；未命中时继续后续判断

### Requirement: Path safety

路径安全检查 SHALL 按 design.md D3-3 的顺序执行，并且不改变已有的拒绝结果。

#### Scenario: Path safety order
- **WHEN** 模式判断结果为拒绝
- **THEN** 最终结果保持拒绝

#### Scenario: External directory ask kept
- **WHEN** 路径在允许目录之外且对应虚拟规则为允许，模式判断结果为询问
- **THEN** 继续后续检查，最终结果仍为询问

#### Scenario: Dotfile and cd-git checks
- **WHEN** 写操作的目标是点文件，或 Bash 命令先切换到允许目录之外再执行 git
- **THEN** 前者按点文件规则处理，后者被拒绝

### Requirement: Decision orchestration

权限判断 SHALL 按 design.md D3-4 的顺序组织各层并返回三态结果。

#### Scenario: Orchestration order
- **WHEN** 请求命中系统白名单，同时存在拒绝规则
- **THEN** 直接返回允许

#### Scenario: Rule deny short-circuits
- **WHEN** 规则判断结果为拒绝
- **THEN** 直接返回拒绝，不再执行权限模式判断和路径安全检查

#### Scenario: Four-layer examples
- **WHEN** 请求依次经过四层判断
- **THEN** 最终结果与各层顺序一致，并附带原因

#### Scenario: Denial threshold
- **WHEN** auto 模式下被拒绝的次数达到 design.md D3-5 规定的阈值
- **THEN** 不再自动判断，改为询问并提示停止重试

#### Scenario: Auto strips dangerous allows
- **WHEN** 进入或退出 auto 模式
- **THEN** 危险的允许规则按 design.md D3-2 暂时停用或恢复

#### Scenario: Missing read-only flag
- **WHEN** 输入没有标明是否只读
- **THEN** 按写操作处理