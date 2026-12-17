## Purpose

规定转录端口与会话端口的存在性检查：调用方以一次调用得知会话是否存在；只存在于兼容插槽里的历史会话在检查时被翻译并导入主后端。同时规定兼容插槽在 Core 侧的注册、路由、列表与删除行为。

## ADDED Requirements

### Requirement: Transcript port reports whether a session holds a transcript

`TranscriptApi::session_exists` SHALL 在会话持有转录时返回 `Ok(true)`：待落盘的会话（进程内已登记初始化、尚未写盘）、主后端已持有转录的会话，以及兼容插槽能承接并完成导入的会话。主后端与插槽都不持有的会话、会话 ID 非法时 SHALL 返回 `Ok(false)`。导入、翻译或 I/O 失败 SHALL 返回相应错误，不以 `Ok(false)` 掩盖。

#### Scenario: Pending session exists without touching storage
- **WHEN** 会话已创建但尚未写盘（待落盘登记表里有它的初始化）
- **THEN** `session_exists` 返回 `Ok(true)`，主后端没有新建转录，插槽没有被调用

#### Scenario: Session held by the primary backend exists
- **WHEN** 主后端上已有该会话的转录
- **THEN** `session_exists` 返回 `Ok(true)`，不调用任何插槽

#### Scenario: Session held only by a compat slot is imported and exists
- **WHEN** 主后端不持有该会话，而某个已注册的兼容插槽能承接它
- **THEN** `session_exists` 先让该插槽翻译并把条目导入首个候选后端，再返回 `Ok(true)`；之后的检查与读写直接落在主后端，插槽不再被翻译

#### Scenario: Session held by nothing does not exist
- **WHEN** 主后端与全部插槽都不持有该会话
- **THEN** `session_exists` 返回 `Ok(false)`，主后端上没有新建转录

#### Scenario: Deleted session held by a slot no longer exists
- **WHEN** 只在插槽里的会话被 `delete_transcript` 删除（插槽已清除它的旧数据）后调用 `session_exists`
- **THEN** 返回 `Ok(false)`，插槽没有被要求翻译

#### Scenario: Import failure is reported
- **WHEN** 插槽承接会话但导入过程中主后端写入失败
- **THEN** `session_exists` 返回该写入错误；故障排除后再次检查完成导入并返回 `Ok(true)`，主后端上没有重复条目

### Requirement: Compat slots are registered, routed and listed

`register_compat_store` SHALL 按插槽类别去重：同类插槽重复注册时，只有双方配置指纹都存在且相等才视为幂等重注册（先注册者保留），否则返回 `AlreadyRegistered`。`unregister_compat_store` SHALL 撤销同类插槽，类别不存在时视为已撤销。

注册了兼容插槽后，会话级接口（读取、写入、排空、迁移、派生）执行前 SHALL 先看主后端是否持有该会话；没有时 SHALL 由第一个能承接的插槽翻译并导入首个候选后端，再继续主后端流程。没有注册任何插槽时，路由行为 SHALL 与未引入插槽时一致。`list_transcripts` 与 `list_session_ids` SHALL 并入插槽持有的会话，同一会话以主后端为准。转换 SHALL 只经主后端的写入路径新增转录，不改动插槽里的旧数据。

#### Scenario: Duplicate slot of the same kind is rejected and unregistering stops it
- **WHEN** 已注册类别为 A 的插槽后再次注册同类插槽，随后撤销类别 A
- **THEN** 再次注册返回 `AlreadyRegistered`；撤销后列表不再包含该插槽的会话，只在插槽里的会话读取返回 `BackendUnavailable`

#### Scenario: Reading a slot-only session imports it first
- **WHEN** 对只在插槽里的会话调用 `read_events`
- **THEN** 转录层先翻译并导入该会话，返回导入后的记录，之后的追加落在主后端且插槽不再被翻译

#### Scenario: Listing merges slots behind the primary backend
- **WHEN** 主后端与插槽持有同一会话，另有只在插槽里的会话
- **THEN** 列表里该会话出现一次且取主后端的摘要，只在插槽里的会话出现在列表里

### Requirement: Deletion never imports and fails when a slot cannot clear its legacy data

`delete_transcript` SHALL NOT 触发插槽导入。会话仍被插槽持有时，删除 SHALL 先让插槽清除它的旧数据：清除成功后再删除主后端上的转录；插槽不清除或清除失败时 SHALL 返回错误，主后端上的转录与插槽里的旧数据都保持原样，转录层不登记任何「已删除」记录。

#### Scenario: Deleting a slot-only session clears its legacy data without importing

- **WHEN** 删除只在插槽里的会话，而插槽支持清除旧数据
- **THEN** 插槽被要求清除一次、没有被要求翻译，主后端上没有新建转录，之后列表与存在性检查都不再给出该会话

#### Scenario: Deletion fails when the slot cannot clear its legacy data

- **WHEN** 删除一个插槽仍持有旧数据的会话，而插槽不清除或清除失败
- **THEN** 删除返回错误，主后端上的转录（如有）与插槽里的旧数据保持原样，会话仍在列表里

#### Scenario: Deleting an imported session removes the transcript and the legacy data

- **WHEN** 删除一个已从插槽导入的会话，而插槽支持清除旧数据
- **THEN** 主后端上的转录与插槽里的旧数据一起被清除，该会话不会被再次导入

### Requirement: Locating a transcript file never imports

`get_transcript_path` SHALL 只做定位：主后端已持有会话时由该后端定位，否则回答没有文件；它 SHALL NOT 触发插槽翻译或导入，也不创建文件。

#### Scenario: Path of a slot-only session is absent without import
- **WHEN** 对只在插槽里的会话调用 `get_transcript_path`
- **THEN** 返回 `Ok(None)`，插槽没有被要求翻译，主后端上没有新建转录

### Requirement: Session port reports whether a session exists

`SessionApi::session_exists` SHALL 对进程内登记的会话（含禁用持久化的会话）返回 `Ok(true)`；未登记的会话 SHALL 交给转录端口的存在性检查回答。转录端口的错误 SHALL 以 `SessionError::Transcript` 返回。

#### Scenario: Registered, imported and unknown sessions
- **WHEN** 会话已在进程内登记，另一会话只在插槽里，第三个会话不存在
- **THEN** 第一个直接回答存在且不访问插槽；第二个经导入后回答存在；第三个回答不存在

#### Scenario: Closed session exists only if it was persisted
- **WHEN** 两个已登记的会话被关闭，其中一个从未写入转录
- **THEN** 写过转录的会话仍回答存在，从未落盘的会话回答不存在
