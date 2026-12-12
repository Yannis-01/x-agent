# Spec Delta

## Purpose

定义 AgentKernel 迁移期不可由宿主或 loop 绕过的会话条件提交、工具副作用未知终态与未闭合调用保全行为，防止并发覆盖和副作用历史被静默抹除。

## ADDED Requirements

### Requirement: 会话事实使用条件提交

Loop 向会话追加用户输入、模型内容、工具结果或中止说明时 SHALL 读取当前消息修订，并将该修订作为预期修订执行条件追加。读取或条件追加失败时 SHALL 报告失败，不得退为无条件写入或自动覆盖外部更新。

#### Scenario: 连续写入使用当前修订
- **WHEN** 新会话从修订 0 开始，Loop 依次追加用户输入和三个模型内容块
- **THEN** 四次追加分别携带预期修订 0、1、2、3，且运行正常完成

#### Scenario: 读取后发生修订竞争
- **WHEN** Loop 读取到修订 0 后、追加前另一写入方把会话修订推进到 1
- **THEN** 本次追加以修订冲突失败，运行报告该错误，且不进行第二次自动追加

### Requirement: 工具副作用未知终态

工具调用已经交给工具运行时后，若运行取消且没有收到结果，Loop SHALL 将该调用结算为 OutcomeUnknown。尚未交给工具运行时的调用 SHALL 结算为 Cancelled；真实结果与取消同时就绪时 SHALL 保留真实结果。

#### Scenario: 并行批次中的在途取消
- **WHEN** 并行调用 a 已开始执行且尚未返回，运行被取消，b 和 c 尚未开始
- **THEN** a 为 OutcomeUnknown，b 和 c 为 Cancelled，且取消后不再发起新调用

#### Scenario: 串行批次中的在途取消
- **WHEN** 独占调用 a 已开始执行且尚未返回，运行被取消，后续调用尚未准备
- **THEN** a 为 OutcomeUnknown，后续调用为 Cancelled，且后续调用不再准备或执行

#### Scenario: 结果与取消同时就绪
- **WHEN** 调用 a 的执行结果与运行取消在同一轮询点同时就绪
- **THEN** Loop 保留 a 的真实结果，不把已完成结果改写为 Cancelled 或 OutcomeUnknown

### Requirement: 未闭合调用保留未知结果

上下文装配遇到缺少有效结果的 ToolUse 时 SHALL 保留该调用，并紧邻其所在消息补充内容为“tool outcome unknown”且标记出错的 ToolResult。已有有效结果 SHALL 保持不变，不得用未知结果覆盖。

#### Scenario: 单个历史调用没有结果
- **WHEN** 历史中存在 ToolUse(old) 但没有有效 ToolResult，随后还有新的用户提示
- **THEN** 模型请求保留 ToolUse(old)，并在新用户提示之前邻接插入 old 的未知错误结果

#### Scenario: 多个未闭合调用及重复标识
- **WHEN** 同一历史消息包含多个未闭合调用，或同一调用标识重复出现
- **THEN** 每个不同标识都有邻接的未知错误结果，同一标识最多补充一次，其他消息内容不丢失

#### Scenario: 完整工具交换保持不变
- **WHEN** 历史中的 ToolUse(old) 已有按消息顺序有效配对的 ToolResult(old)
- **THEN** 原调用、原结果及结果文本保持不变，且不追加未知结果

#### Scenario: 无效结果不冒充回执
- **WHEN** 输入包含没有前置 ToolUse 的孤儿结果，或出现在对应调用之前的乱序结果
- **THEN** 该结果不作为有效回执保留，可定位的未闭合调用仍获得未知错误结果
