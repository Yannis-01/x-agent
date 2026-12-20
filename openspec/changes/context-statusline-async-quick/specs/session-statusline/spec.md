## ADDED Requirements

### Requirement: 用量装配不得阻塞异步运行时

状态简报的用量装配 SHALL 全链路异步：`StatuslineUsage` 端口的方法 MUST NOT 在内部同步等待
Future，装配路径上 MUST NOT 出现 `futures_executor::block_on`（或其他阻塞桥）。工具清单读取经
`ToolCatalogApi::list_tools` 的异步契约读取；清单服务缺席、读取失败或清单为空时，当前占用 MUST
按空清单估算，其余简报字段保持原状。

#### Scenario: 工具清单异步读取
- **WHEN** 工具清单服务在场，状态简报请求进入 `current_usage`
- **THEN** 清单经 `list_tools` 异步读取一次，当前占用按该清单计入，且装配过程没有阻塞调用

#### Scenario: 清单服务缺席
- **WHEN** 运行代次里没有 `ToolCatalogService`
- **THEN** 当前占用按空清单估算，简报其余字段与有清单时同一路径产出

#### Scenario: 清单读取失败
- **WHEN** `list_tools` 返回错误
- **THEN** 按空清单估算当前占用，简报不整体失败

### Requirement: 简报字段取值不因异步化改变

异步化 MUST NOT 改变任何简报字段的取值来源与回退规则：`cost`、`addedDirs`、`vimMode` 仍按
设计作为客户端入参原样保留，内核不计算、不采集；`model`、`permissionMode`、`sessionName`、
`contextWindow`、`exceeds200kTokens` 的取数与回退规则与改动前一致。

#### Scenario: 客户端给的 cost 与 addedDirs 原样透传
- **WHEN** 请求体带有 `cost` 与 `addedDirs`
- **THEN** 简报（命令的标准输入）里这两项与请求体逐字一致

#### Scenario: 用量来源缺席时保留请求体
- **WHEN** 计量服务或工具清单服务缺席
- **THEN** `contextWindow` 与 `exceeds200kTokens` 保持请求体的值，端点仍正常执行命令
