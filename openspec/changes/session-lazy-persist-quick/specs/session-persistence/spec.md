## ADDED Requirements

### Requirement: 会话转录在第一次真实写入时落盘

`create_session` SHALL NOT 在磁盘上创建会话转录文件。会话的 init 条目 SHALL 登记在进程内，
并在该会话的第一次转录写入时与本次条目一起落盘，且 init SHALL 仍是转录的首条记录。

#### Scenario: 创建后不发消息

- **WHEN** 调用 `create_session` 且之后不写入任何消息
- **THEN** 会话目录下没有新建的转录文件，`create_transcripts` 不被调用，`list_sessions` 不返回
  这个会话

#### Scenario: 第一条消息触发落盘

- **WHEN** 一个尚未落盘的会话追加第一条消息
- **THEN** 先写入 init 条目再写入这条消息，转录首条记录是 init，消息修订与「创建时即写 init」
  的布局一致

#### Scenario: 并发写入只物化一次

- **WHEN** 同一个尚未落盘的会话并发发起多次写入
- **THEN** init 只写一次，物理上只有一条 init 记录

#### Scenario: 物化失败可重试

- **WHEN** 物化时建转录或写 init 失败
- **THEN** 该次写入返回错误、登记保留，下一次写入重新尝试物化

#### Scenario: 空会话关闭后不复存在

- **WHEN** 一个从未落盘的会话被关闭，随后按 ID 打开
- **THEN** `open_session` 返回 `NotFound`

### Requirement: 待落盘会话的转录操作语义

对尚未落盘的会话，`flush` SHALL 返回成功且不建文件；`relocate_transcript` SHALL 只更新登记的
落点目录而不迁移文件；`delete_transcript` SHALL 丢弃登记并按「没有可删转录」成功返回；
`read_events` SHALL 返回空转录而不是路由缺失错误。

#### Scenario: cd 之后第一次落盘

- **WHEN** 尚未落盘的会话先 `cd` 到新目录，再追加第一条消息
- **THEN** 转录文件创建在新项目目录下，`flush` / `relocate_transcript` 都不创建文件

#### Scenario: 关闭与删除空会话

- **WHEN** 对一个尚未落盘的会话执行关闭或删除
- **THEN** 两个操作都成功，磁盘上不留下转录文件，进程内也不残留它的登记

### Requirement: 记账类元数据不制造空会话文件

cwd 记录与 git 分支这两条自动记账事实 SHALL 在会话尚未落盘时跳过写入，并在会话落盘后的第一条
消息补写；显式写入（消息、创建时带标题、改标题/标签、`cd`、Worktree 进入/退出）不受此限制。

#### Scenario: 创建会话不写记账事实

- **WHEN** 新建会话并触发 `session-meta/create` 初值钩子
- **THEN** cwd 记录与 git 分支都不落盘，磁盘上没有转录文件

#### Scenario: 第一条消息后补写

- **WHEN** 该会话追加第一条消息
- **THEN** cwd 记录与 git 分支随后各写入一条事实，值与会话当前目录 / 当前分支一致

#### Scenario: 已有值不重复写

- **WHEN** cwd 记录或 git 分支已经存在
- **THEN** 后续消息不追加重复事实（写入前按值比对）

### Requirement: 会话列表不列出空会话

`list_sessions` SHALL 不返回标题回退到默认值 `(session)` 的会话，即既没有用户自定义标题、也没有
AI 标题、也没有首条 prompt（任何用户消息）的会话。

#### Scenario: 只有 init 条目的会话

- **WHEN** 磁盘上存在一个只有 init 条目、没有任何消息的会话
- **THEN** `list_sessions` 不返回它，它也不占用分页名额

#### Scenario: 有标题没有消息的会话

- **WHEN** 会话有用户自定义标题但没有消息
- **THEN** `list_sessions` 仍然返回它，标题为该自定义标题

#### Scenario: 按 ID 查询不受影响

- **WHEN** 用 `get_session` 按 ID 查询一个空会话（会话仍在本进程存活）
- **THEN** 正常返回它的信息
