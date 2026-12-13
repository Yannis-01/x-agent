## ADDED Requirements

### Requirement: 关闭会话连带关闭子代理下级会话

`SessionApi::close_session` SHALL 关闭被点名会话的全部已登记**子代理**下级会话（`parent_type` 为
`ParentType::Parent` 的那些，派发层与团队成员经 `create_session` 建立、分叉时带 `agent_id` 的继承型
分叉也属于此类），并递归到更深的下级：子会话、孙会话……都在同一次调用里销毁。关闭顺序 SHALL 为
先更深的下级、再直接下级、最后是被点名的会话本身。

`fork_session` 派生出来的分支（`ParentType::ForkRoot`）是独立会话，SHALL NOT 随父会话关闭，也不经
它继续下探；旧转录缺 `parentType` 的会话同样按独立会话处理。

下级会话 SHALL 各自完整走一遍 dispose 链：flush 转录、从注册表移除、发布一次
`session/next/closed`。事件里的关闭原因 SHALL 沿用本次调用的原因，不下级另造原因。

未登记的下级（进程重启后尚未打开，或只在磁盘上有转录）SHALL NOT 参与连带关闭：它们没有内存
状态可销毁。与被关闭会话没有父子关系的已登记会话 SHALL NOT 受影响。

#### Scenario: 关闭父会话连带关闭子会话与孙会话

- **WHEN** 注册表里登记了父会话、它的子会话、子会话的孙会话，以及一个无关会话，然后关闭父会话
- **THEN** 父会话、子会话、孙会话都已从注册表移除，无关会话仍在
- **AND** 三者各发布一次 `session/next/closed`，孙会话在子会话之前、子会话在父会话之前

#### Scenario: 分叉出来的独立会话不随父会话关闭

- **WHEN** 父会话下挂着一个 `fork_session` 派生的分支会话（`ParentType::ForkRoot`）与一个派发形态的
  子代理会话（`ParentType::Parent`），然后关闭父会话
- **THEN** 只有子代理会话被关闭，分支会话仍在注册表里、可继续打开与读写自己的转录

#### Scenario: 下级继承父会话的关闭原因

- **WHEN** 以 `Switch` 为原因关闭父会话，父会话挂着两个子会话
- **THEN** 三个 `session/next/closed` 载荷的 `reason` 都是 `Switch`

#### Scenario: 重复关闭不重复销毁下级

- **WHEN** 父会话已经带着全部下级关闭过一次，之后再关闭一次
- **THEN** 第二次按未登记处理并返回 `NotFound`（沿用变更前的语义），没有新的 `session/next/closed`
  发布，也没有额外的转录 flush

### Requirement: 删除会话清除会话数据目录

`SessionApi::delete_session` SHALL 在成功返回前清除该会话的数据目录
（`get_session_data_dir` 指向的目录），无论该会话有没有主转录文件。

没有主转录文件的会话（`disable_persistence`、或主转录已被删除而 `media/`、`subagents/` 仍在）
SHALL 同样清除数据目录。数据目录本来就不存在时删除 SHALL 照常成功，不报错。

删除只清该会话自己的数据目录：会话目录之外的同名文件、其他会话的目录 SHALL NOT 被删除。

#### Scenario: 有主转录文件的会话删除后数据目录消失

- **WHEN** 会话写过转录、数据目录里有子代理记录，调用删除
- **THEN** 转录文件与数据目录都不再存在

#### Scenario: 没有主转录文件的会话删除后数据目录同样消失

- **WHEN** 会话从不写转录（`disable_persistence`），数据目录里只有 `media/` 或 `subagents/` 内容，
  调用删除
- **THEN** 数据目录不再存在

#### Scenario: 数据目录不存在时删除照常成功

- **WHEN** 会话只有元数据与主转录文件，数据目录本来就不存在，调用删除
- **THEN** 删除返回成功，主转录文件不再存在
