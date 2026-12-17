## ADDED Requirements

### Requirement: 分叉会话的 `session/created` 显式标记分叉

`SessionApi::fork_session` 登记新会话之后 SHALL 对新会话发布恰好一次 `session/created`，其
`params` SHALL 包含 `isFork = true`，并 SHALL 继续包含 `parentSessionId`（来源会话 ID）、`forkMode`
（`clone` / `branch`）与 `parentType`（`root` / `fork_root` / `parent`）；子代理形态 SHALL 额外包含
`agentId`。`ForkOptions.custom_title` 非空时 `params` SHALL 同时包含 `title`；`disable_persistence` 为真时
`params` SHALL 同时包含 `disablePersistence = true`。普通创建会话的 `session/created` SHALL NOT
包含 `isFork`。

#### Scenario: clone 分叉的创建事件带显式标记
- **WHEN** 以 `ForkMode::Clone` 分叉会话 S
- **THEN** 新会话收到一次 `session/created`，`params.isFork == true`、`params.parentSessionId == S`、
  `params.forkMode == "clone"`、`params.parentType == "fork_root"`

#### Scenario: 子代理分叉带 agentId
- **WHEN** 以 `agent_id = Some("a")` 分叉会话 S
- **THEN** `params.agentId == "a"`、`params.parentType == "parent"`、`params.isFork == true`

#### Scenario: 自定义标题进入创建参数
- **WHEN** 以 `custom_title = Some("分叉")` 分叉会话 S
- **THEN** `params.title == "分叉"`；未给出 `custom_title` 时 `params` 不含 `title`

#### Scenario: 不落盘分叉同样带标记
- **WHEN** 以 `disable_persistence = true` 分叉会话 S
- **THEN** 新会话的 `session/created.params.isFork == true` 且 `params.disablePersistence == true`

#### Scenario: 普通创建不带标记
- **WHEN** 以 `create_session` 创建会话
- **THEN** 其 `session/created.params` 不含 `isFork`

### Requirement: session-meta 在分叉会话创建时继承来源会话的元数据

`session-meta` 收到带分叉标记的 `session/created` 时，SHALL 在发布 `session-meta/create` 之前把来源
会话当前快照中目标会话**缺失**的键写入目标会话；目标会话已有的键 SHALL 保持不变。每个继承键
SHALL 经普通写入链路提交（`pre/session-meta-change` 可拦截该键、事实以 `MetadataChanged` 追加到目标
会话的转录、发布 `post/session-meta-change` 与一次 `session/updated`）。来源会话快照不可读时
SHALL 记录告警并照常发布 `session-meta/create`；目标会话写入失败时 SHALL 在首次失败后停止继承并
照常发布 `session-meta/create`。`created` 声明新会话不落盘（`disablePersistence`）时 SHALL NOT 读取
来源会话、SHALL NOT 写入目标会话。不带分叉标记的 `session/created` SHALL NOT 触发继承。

#### Scenario: 补齐缺失的键
- **WHEN** 来源会话有键 `{A, B, C}`，分叉会话的转录里只有 `{A}`
- **THEN** 分叉会话继承后读到 `{A, B, C}`，其中 `B`、`C` 各对应一条目标会话转录里的 `MetadataChanged`
  事实与一次 `session/updated`；`A` 的值与来源转录复制来的一致，未被重写

#### Scenario: 不覆盖目标已有的键
- **WHEN** 分叉会话在继承前已有 `custom_title = "分叉"`，而来源会话的 `custom_title = "原会话"`
- **THEN** 继承后分叉会话的 `custom_title` 仍为 `"分叉"`

#### Scenario: 初值 hook 在继承之后运行
- **WHEN** 分叉会话的 `created` 带有 `title` 参数
- **THEN** `session-meta/create` 发布时目标会话已带继承值，标题插件按 `title` 写入的值是最终值

#### Scenario: pre hook 拒绝某个键
- **WHEN** `pre/session-meta-change` 拒绝对键 `B` 的写入
- **THEN** `B` 不进入目标会话，其余缺失键照常继承，`session-meta/create` 照常发布

#### Scenario: 来源快照不可读
- **WHEN** 读取来源会话快照失败
- **THEN** 记录告警，不写入任何键，`session-meta/create` 照常发布

#### Scenario: 不落盘分叉不继承
- **WHEN** 分叉会话的 `created` 带 `disablePersistence = true`（没有转录）
- **THEN** session-meta 不读取来源会话、不写入目标会话，`session-meta/create` 照常发布

#### Scenario: 落盘会话写入失败即停
- **WHEN** 分叉会话有转录，但对它的首次继承写入返回 `Persist`
- **THEN** 不再尝试其余缺失键，`session-meta/create` 照常发布

#### Scenario: 普通创建不继承
- **WHEN** `session/created` 的参数不含 `isFork`
- **THEN** session-meta 不读取任何来源会话，只建立空投影并发布 `session-meta/create`
