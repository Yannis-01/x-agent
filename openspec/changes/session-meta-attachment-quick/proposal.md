# metadata_change 改为 attachment 消息落盘

## 动机

`session-meta` 的元数据事实（`MetadataChanged`）当前以 `type=system`、
`subtype=metadata_changed` 的条目落盘。用户要求改为以 attachment 消息形式写入 jsonl：
条目 `type` 为 `attachment`，`subtype` 为 `metadata-change/{meta-name}`，原有数据字段保持不变，
默认 `isMute` 为 `true`。本次不考虑旧 `system/metadata_changed` 形态的兼容读取。

## 变更内容

- 元数据事实落盘形态改为 `type=attachment`、`subtype=metadata-change/{name}`、`isMute=true`；
  `sessionId`、`plugin_name`、`name`、`value`、`deleted`、`source`、
  `metadata_projection_revision`、`expected_metadata_projection_revision` 字段保持一致。
- 转录条目类别判别把 `attachment` + `metadata-change/` 前缀识别为 `MetadataChanged`；
  旧的 `system/metadata_changed` 不再识别为元数据事实。
- 元数据投影、cwd 恢复、会话视图投影、分支/分叉复制与列表计数按新形态工作；
  元数据 attachment 不进入会话消息视图。

## 不做的事

- 不改外部契约仓 `CodeAgentContracts` 的类型定义与 `EntryInput` 形状。
- 不保留旧 `system/metadata_changed` 条目的读取兼容。
- 不改 `session_meta` 表结构、HTTP 接口与事件形状。
