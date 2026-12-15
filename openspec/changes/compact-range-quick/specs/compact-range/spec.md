## ADDED Requirements

### Requirement: 消息 id 进入模型请求

上下文服务 SHALL 暴露消息适配器登记入口：`Message` 转换成 `AdapterMessage` 之后，把原始
`Message` 与转换结果交给已登记的函数改写。`compact-range` SHALL 通过该入口把
`<message-id>msg-N</message-id>` 拼到 user / assistant 消息尾部；`msg-N` 是当前会话内可解析回
持久化消息标识的引用标签。注入 MUST 幂等（只在尾部已有同一标签时跳过）、MUST 只改模型侧
内容，MUST NOT 改写持久化转录。子代理请求 MUST NOT 注入标签，与子代理不能调用压缩工具一致。

#### Scenario: 标签进入请求
- **WHEN** 会话里有一条 user 消息与一条 assistant 消息，`compact-range` 已挂载
- **THEN** `get_request_context` 返回的两条模型消息正文尾部各带一个与消息标识一致的
  `<message-id>msg-N</message-id>` 标签，且该标签可在当前会话解析回对应消息标识

#### Scenario: 未挂载不改变请求
- **WHEN** 运行代次里没有 `compact-range`
- **THEN** `get_request_context` 的消息正文与未引入 hook 前逐字一致

#### Scenario: 重复求值幂等
- **WHEN** 同一条消息被多次组装进请求
- **THEN** 正文里同一标识只出现一个 `<message-id>` 标签

#### Scenario: 子代理不注入
- **WHEN** 请求来源是 `subagent`
- **THEN** 模型消息正文不追加标签，也不为消息分配编号

### Requirement: range-compress 工具

系统 SHALL 注册 `range-compress` 工具，输入为区间起点、终点与摘要。合法区间 SHALL 被替换为
一条合成的摘要 user 消息（`SessionApi::replace_message` 的 `replace` 写入），而不是在每次模型
请求时按 tool_use 重新演算。全部区间在写入前校验；校验不通过 SHALL 返回结构化工具错误且
不写会话。写入中途失败时 SHALL 返回 `partial` 回执并列出已生效区间；修订冲突只重试未提交
区间，目标内容已变化时 MUST NOT 用旧摘要覆盖。

#### Scenario: 压缩历史区间
- **WHEN** 模型给出当前消息视图内成对、顺序正确且不包含本轮调用消息的区间
- **THEN** 会话里该区间被替换为一条 `compress-{start}-{end}` 摘要消息，工具结果报告替换条数

#### Scenario: 端点不存在
- **WHEN** 起点或终点不在当前消息视图里
- **THEN** 返回 `not found` 的工具错误，会话不变

#### Scenario: 顺序倒置
- **WHEN** 起点索引大于终点索引
- **THEN** 该区间被跳过并返回校验错误，不写会话

#### Scenario: 吞掉本轮调用
- **WHEN** 区间覆盖了发起本次工具调用的 assistant 消息
- **THEN** 返回校验错误并说明区间不得包含本轮调用，不写会话

### Requirement: 装配

bootstrap SHALL 在会话服务与上下文服务发布之后挂载 `compact-range`，并把工具运行时的根作用域
交给它；缺少工具运行时 SHALL 只降级工具注册，消息 id 适配器照常登记。

#### Scenario: 挂载后可解析
- **WHEN** bootstrap 完成上下文侧服务挂载
- **THEN** `codeagent.compact.range` 可解析；默认关闭时 `range-compress` 不出现在工具目录里

#### Scenario: 显式开启后工具可见
- **WHEN** 进程开关或用户设置开启区间压缩
- **THEN** `range-compress` 出现在工具目录里

#### Scenario: 缺工具运行时
- **WHEN** 运行代次里没有工具运行时
- **THEN** 服务照常发布、消息 id 适配器照常登记，只是不注册工具
