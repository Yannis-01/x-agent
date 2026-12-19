## Purpose

规定 `session-management` 的 `codeagent/` 目录内会话操作的存在性判据：以 `SessionApi::session_exists` 为唯一出口，写路径先判后写、读路径区分「未登记」与「不存在」、事件与跟踪状态不先于存在性确认。

## ADDED Requirements

### Requirement: Write paths confirm existence before producing side effects

会话作用域的写路径 SHALL 在产生任何副作用（创建目录、写入文件、落库、发布事件、登记内存条目）之前判定会话存在。

#### Scenario: File backup skips an absent session
- **WHEN** `PostToolUse` 或 `tool.execute.result` 事件带来一个不存在的 `session_id`
- **THEN** `file_backup` 不创建备份目录、不写备份文件、不落 `file_history_changes`/`file_history_reads` 行、不发布 `file-history/updated`、不登记内存可逆变更，并记一条说明跳过原因的日志

#### Scenario: Detached metadata write rejects an absent session
- **WHEN** 会话元数据的 detached（离线）准入遇到一个不存在的会话
- **THEN** 返回 `NotFound` 语义的错误，不写入 `MetadataChanged` 事实，不落 `session_meta_checkpoint` 行

#### Scenario: Backend failure is not treated as absence
- **WHEN** 存在性判定因转录后端故障而失败
- **THEN** 写路径原样返回该错误，不当作「会话不存在」跳过

### Requirement: Creation rejects an id that already holds a transcript

`Session::create` SHALL 在登记前确认 ID 未被占用；磁盘上已有转录的 ID SHALL 按「已存在」拒绝，不得向既有转录追加第二条 init。

#### Scenario: Duplicate creation is refused
- **WHEN** 以磁盘上已有转录的会话 ID 调用 `create_session`
- **THEN** 返回 `InvalidInput("session already registered")`，既有转录、消息与元数据保持原样

#### Scenario: Switch scenario reuses the id
- **WHEN** 创建请求的 `dispose_session_id` 等于请求的会话 ID（销毁旧会话并复用 ID）
- **THEN** 存在性判定不拒绝本次创建

### Requirement: Deletion checks existence before fencing

`delete_transcript` SHALL 先判定会话是否存在，再置删除栅栏；不存在的会话 SHALL 返回 `NotFound`，且不得留下不可回滚的删除栅栏。

#### Scenario: Deleting an absent session leaves no fence
- **WHEN** 删除一个不存在的会话
- **THEN** 返回 `NotFound`；该 ID 之后仍可被创建与写入

#### Scenario: Creating transcripts is idempotent or refused
- **WHEN** 对已登记的会话调用 `create_transcripts`
- **THEN** 幂等成功，不重复建目录或空文件
- **WHEN** 对未登记但已存在的会话调用 `create_transcripts`
- **THEN** 采纳既有转录
- **WHEN** 对既不登记也不存在的 ID 调用 `create_transcripts`
- **THEN** 返回 `NotFound`，不建目录与空文件

### Requirement: Compaction confirms existence before publishing events or tracking state

`compact` 与 `compact_auto` SHALL 在发布任何压缩事件、创建跟踪条目之前确认会话存在。

#### Scenario: Absent session produces no compaction events
- **WHEN** 对不存在的会话请求压缩
- **THEN** 不发布 `compact/manual-requested`、`compaction/started`、`compaction/ended`、`compaction/completed`，并返回类型化的 `SessionNotFound`

#### Scenario: Absent session does not open the circuit breaker
- **WHEN** 自动压缩遇到不存在的会话
- **THEN** 不创建跟踪条目、不累加 `consecutive_failures`，该 ID 不会被永久熔断

### Requirement: Read paths distinguish absent from empty

只读路径 SHALL 区分「会话不存在」与「会话存在但没有记录」。

#### Scenario: Display view of an absent session
- **WHEN** 展示视角读到空记录
- **THEN** 复核存在性，不存在返回 `NotFound`，存在则返回空列表

#### Scenario: Worktree and media operations on an absent session
- **WHEN** 对不存在的会话进入/退出 worktree 或列出媒体
- **THEN** 返回 `NotFound` 语义，不以「没有 worktree 记录」或「没有媒体目录」替代存在性判断
