## Purpose

规定会话权限模式在权限插件中的可观察管理行为，使会话初始化、主动选择、查询补建、退出计划模式和会话销毁使用同一份内存事实，并与配置插件的读取职责及既有授权接口保持明确边界。

## ADDED Requirements

### Requirement: Unified session mode selection

会话模式服务 SHALL 提供统一的新增和修改能力，并遵循 design.md D1-3、D1-4 定义的输入与优先关系。

#### Scenario: Explicit initial selection
- **WHEN** 对尚无记录的会话明确选择模式
- **THEN** 返回按 D1-4 建立的模式状态

#### Scenario: Configured initialization
- **WHEN** 对尚无记录的会话未指定模式，配置插件返回已配置的默认模式
- **THEN** 返回按 D1-4 初始化并保存的状态

#### Scenario: Missing or failed settings
- **WHEN** 初始化所需配置缺失或配置插件调用失败
- **THEN** 按 D1-4 的回退和内存保留行为返回

#### Scenario: Existing state lookup
- **WHEN** 对已有记录的会话查询或未指定目标地设置
- **THEN** 按 D1-4 返回已有状态

#### Scenario: Explicit update
- **WHEN** 对已有记录的会话指定新的有效目标
- **THEN** 按 D1-5 更新并返回状态

#### Scenario: Explicit mode rejection
- **WHEN** 显式输入或目标模式无法用于切换
- **THEN** 按 D1-3、D1-4 返回错误并保持旧状态

#### Scenario: Invalid configured mode
- **WHEN** 配置插件返回不能用于初始化的默认模式
- **THEN** 按 D1-4 的配置值处理约定返回

### Requirement: Plan restoration

会话模式服务 SHALL 区分明确选择与恢复操作，并执行 design.md D1-5、D1-6 的 plan 前置记录规则。

#### Scenario: Remember and repeat plan
- **WHEN** 已有会话进入并重复选择 plan
- **THEN** 按 D1-5 保存和保留前置模式

#### Scenario: Restore previous mode
- **WHEN** 用户对带前置记录的 plan 会话执行恢复
- **THEN** 按 D1-6 恢复目标并清理前置记录

#### Scenario: Explicit exit target
- **WHEN** plan 会话明确选择另一个模式
- **THEN** 按 D1-5 处理指定目标

#### Scenario: Missing previous mode
- **WHEN** plan 会话没有前置模式且执行恢复
- **THEN** 按 D1-6 执行缺失前置模式的处理

#### Scenario: Idempotent restore
- **WHEN** 对非 plan 会话或缺失记录执行恢复
- **THEN** 按 D1-6 返回完整结果

### Requirement: Configuration plugin consumption

权限模式服务 SHALL 从配置插件发布的合并配置读取能力获取初始化信息，行为见 design.md D1-7；模式管理操作不修改配置。

#### Scenario: No settings mutation
- **WHEN** 会话初始化、切换、恢复或删除
- **THEN** 配置内容保持不变，读取分支遵循 D1-7

#### Scenario: Working directory lookup
- **WHEN** 初始化需要读取配置，会话模块返回或未返回工作目录
- **THEN** 按 D1-7 使用返回的目录或默认目录读取配置

### Requirement: Memory lifetime and isolation

服务 SHALL 按 design.md D1-2、D1-6 管理会话隔离与内存生命周期。

#### Scenario: Session destruction
- **WHEN** 一个会话明确销毁并删除其模式记录
- **THEN** 按 D1-6 清理该会话，对其他会话无影响

#### Scenario: New process memory
- **WHEN** 新进程建立新的内存实例
- **THEN** 按 D1-6 重新初始化，不恢复旧内存选择

#### Scenario: Scope separation
- **WHEN** 不同可信作用域使用相同 session 字符串
- **THEN** 按 D1-2 分别保存和查询

#### Scenario: Invalid scope
- **WHEN** 会话身份缺少 D1-3 要求的字段
- **THEN** 返回 D1-3 规定的输入错误

### Requirement: Atomic updates and authorization compatibility

服务 SHALL 按 design.md D1-8 保证完整状态的并发提交，并保留既有高级授权方法的回执语义。

#### Scenario: Concurrent initialization
- **WHEN** 同一会话的两个首次查询并发到达
- **THEN** 按 D1-8 返回一致的初始化结果

#### Scenario: Initialization versus explicit choice
- **WHEN** 首次查询与明确选择竞争
- **THEN** 按 D1-8 的提交顺序返回，不以迟到初始化覆盖明确选择

#### Scenario: Versioned grant replay
- **WHEN** 既有模式授权命令以相同或不同内容重试
- **THEN** 按 D1-8 的命令回执约定处理

#### Scenario: Deleted grant target
- **WHEN** 新的高级授权命令指向已删除会话
- **THEN** 按 D1-8 返回缺失记录的结果

### Requirement: Mode extensibility

会话模式服务 SHALL 沿用现有模式扩展查询，按 design.md D1-3 使用业务模式 ID。

#### Scenario: Extensible modes
- **WHEN** 选择已注册的自定义模式或未注册的模式
- **THEN** 分别按 D1-3 的可扩展与错误约定处理
