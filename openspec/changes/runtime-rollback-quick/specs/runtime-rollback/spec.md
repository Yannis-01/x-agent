## ADDED Requirements

### Requirement: 摘要依赖就绪

独立执行 SHALL 在摘要或运行时插件等待服务时允许其完成激活，并在依赖持续缺失时有界退出。

#### Scenario: 摘要服务重挂载
- **WHEN** 摘要插件等待重挂载中的依赖并在时限内激活
- **THEN** 启动继续且只提交一次输入

### Requirement: 工具清单遵守实例策略

Loop SHALL 对上下文给出的工具清单应用实例的允许和拒绝规则。

#### Scenario: 自定义上下文提供拒绝项
- **WHEN** 上下文提供 Read 和 Glob 且实例拒绝 Glob
- **THEN** 模型能看到 Read 且看不到 Glob
