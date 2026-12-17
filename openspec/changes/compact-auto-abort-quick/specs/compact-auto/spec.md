## ADDED Requirements

### Requirement: 自动压缩随 Run 中止而结束

compact-auto SHALL 在 Run 被受理中止时取消该 Run 在途的自动压缩：订阅 agent-runtime 的
`agent-runtime/agent.aborting` 与 `agent-runtime/loop.aborting`，按会话取消属于同一 Run 的在途
压缩令牌。被取消的压缩 MUST 以 `Aborted` 结束并发布 `reason=Aborted` 的 `compaction/ended`，
MUST NOT 计入会话熔断，MUST NOT 写入会话。压缩主流程 MUST 保持不变。

#### Scenario: 在途压缩被中止

- **WHEN** 自动压缩正在等待压缩引擎，且 agent-runtime 发布了同一 Run 的 `agent.aborting`
- **THEN** 该压缩以 `Aborted` 结束，`BeforeTurnStart` 生命周期在引擎返回前放行，
  `compaction/ended` 的 `reason` 为 `Aborted`

#### Scenario: Loop 中止同样生效

- **WHEN** 自动压缩正在等待压缩引擎，且 agent-runtime 只发布了同一 Run 的 `loop.aborting`
- **THEN** 该压缩以 `Aborted` 结束，轮次开始的生命周期放行

#### Scenario: 其他 Run 的中止不影响在途压缩

- **WHEN** 自动压缩正在等待压缩引擎，且 agent-runtime 发布了另一个 Run 的中止事件
- **THEN** 该压缩继续等待引擎并按引擎的结果结束

#### Scenario: 中止不计入熔断

- **WHEN** 同一会话的自动压缩连续多次被 Run 中止打断
- **THEN** 之后达到阈值的轮次仍然触发自动压缩

### Requirement: 中止早于压缩开始

中止事件早于压缩登记到达时，compact-auto SHALL 让该 Run 内更晚开始的压缩直接以 `Aborted`
结束，MUST NOT 调用压缩引擎；其他 Run 的压缩 MUST NOT 受影响。

#### Scenario: 中止先于压缩登记

- **WHEN** 某 Run 的中止事件已到达，随后同一 Run 的轮次开始达到自动压缩阈值
- **THEN** 压缩请求带已取消的令牌进入压缩服务，以 `Aborted` 结束，压缩引擎没有被调用

#### Scenario: 新 Run 不受旧中止影响

- **WHEN** 某 Run 的自动压缩因中止结束，随后同一会话的新 Run 达到阈值
- **THEN** 新 Run 的自动压缩正常调用压缩引擎
