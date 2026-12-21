## ADDED Requirements

### Requirement: Metadata changes persist as attachment entries

`session-meta` 的元数据事实 SHALL 以 attachment 条目落盘：顶层 `type` 为 `attachment`，
`subtype` 为 `metadata-change/{meta-name}`（`{meta-name}` 是元数据字段名 `name`），
`isMute` SHALL 为 `true`；`sessionId`、`plugin_name`、`name`、`value`、`deleted`、`source`、
`metadata_projection_revision`、`expected_metadata_projection_revision` 字段 SHALL 保持原名称与取值。

#### Scenario: Set writes the attachment shape

- **WHEN** 通过 `session-meta` 写入一个元数据键
- **THEN** 转录新增一条 `type=attachment`、`subtype=metadata-change/<name>`、`isMute=true` 的条目，
  条目含原元数据字段且没有顶层 `message`

#### Scenario: Delete writes a muted tombstone

- **WHEN** 删除一个元数据键
- **THEN** 转录新增一条 `deleted=true` 的同形态 attachment 条目

### Requirement: Metadata attachment entries are classified as metadata

磁盘条目判别 SHALL 仅把 `type=attachment` 且 `subtype` 以 `metadata-change/` 开头（后缀非空）
的条目识别为 `MetadataChanged`；该条目 SHALL 不进入会话消息视图、不计入消息数，
但 SHALL 参与元数据投影与基于元数据的会话恢复。

#### Scenario: Projection reads back the value

- **WHEN** 从磁盘重建元数据投影
- **THEN** 新形态 attachment 条目投影出对应的 `(plugin_name, name, value)`，删除条目移除该键

#### Scenario: cwd restores from attachment fact

- **WHEN** 重新打开会话且转录含 `metadata-change/cwd` 条目
- **THEN** 当前工作目录取最后一条 cwd 事实

#### Scenario: Old system metadata entry is ignored

- **WHEN** 转录中存在旧形态 `type=system`、`subtype=metadata_changed` 的条目
- **THEN** 该条目不被识别为元数据事实，不参与元数据投影与 cwd 恢复
