## Purpose

规定会话媒体的统一路径、类型、会话数据目录解析、落盘布局、元数据索引与增删改查列接口。

## ADDED Requirements

### Requirement: Media paths are canonical and validated

媒体路径 SHALL 是一个字符串 URI，采用 `//<sid>/<type>/<id>`，其中 `sid` 是 UUID 形状的会话 ID，`type` 是小写的 `image`、`video`、`audio`、`plain` 或 `application`，`id` 只含 `[A-Za-z0-9_-]` 且长度为 1～128。所有带路径的接口 SHALL 同时接收 `session_id`：路径为 `///<type>/<id>` 时 SHALL 用该会话补齐成 `//<sid>/<type>/<id>`；路径本身已带 `sid` 时 SHALL 原样使用并忽略 `session_id` 参数。解析 SHALL 在访问磁盘前完成全部校验。

#### Scenario: Canonical path round trip
- **WHEN** 解析 `//11111111-1111-4111-8111-111111111111/image/pic-1`
- **THEN** 得到类型 `Image` 与 ID `pic-1`，输出与原路径相同

#### Scenario: Session omitted
- **WHEN** 接口的 `session_id` 为 `11111111-1111-4111-8111-111111111111`，路径为 `///audio/voice-1`
- **THEN** 解析为 `//11111111-1111-4111-8111-111111111111/audio/voice-1`

#### Scenario: Full path ignores the session parameter
- **WHEN** 接口的 `session_id` 为会话 A，路径为 `//会话 B/audio/voice-1`
- **THEN** 路径保留会话 B，会话 A 参数被忽略

#### Scenario: Invalid segments
- **WHEN** 依次解析 `image/pic`、`//sid/unknown/x`、`//sid/image/..`、`//sid/image/`
- **THEN** 依次返回 `InvalidPath`、`InvalidType`、`InvalidId`、`InvalidPath`

### Requirement: Media is stored under the session data directory

媒体文件 SHALL 存放在 `<session-data-dir>/media/<type>/<id>`。会话数据目录 SHALL 在 `{config_home}/projects/*/<sid>` 中按修改时间取最新者；只有 `{config_home}/projects/*/<sid>.jsonl` 转录时 SHALL 使用转录所在项目下的 `<sid>` 目录；没有任何候选时返回 `NotFound`。

#### Scenario: File location
- **WHEN** 对会话写入一条 `image` 媒体
- **THEN** 字节落在该会话目录的 `media/image/<id>`

#### Scenario: Detached session with only a transcript
- **WHEN** 项目目录下只有 `<sid>.jsonl`，没有 `<sid>/` 目录
- **THEN** 写入使用 `<project>/<sid>/media/<type>/<id>`，并在需要时创建目录

#### Scenario: Unknown session
- **WHEN** 用没有目录也没有转录的合法会话 ID 写入
- **THEN** 返回 `NotFound`

### Requirement: Metadata index is recoverable

每个会话 SHALL 维护 `<session-data-dir>/media/index.json`，记录类型、ID、子类型、字节数、创建时间与更新时间。索引不存在或不可解析时 SHALL 从媒体文件重建，`subtype` 为空、时间取文件修改时间；索引可解析时 SHALL 直接使用。

#### Scenario: Read after index loss
- **WHEN** 写入一条媒体后删除 `media/index.json`，再调用 `get_media` 与 `list_media`
- **THEN** 两次都能看到该媒体，`subtype` 为 `None`

### Requirement: Media supports create, read, update, delete and list

组件 SHALL 提供 `to_media(session_id, type, subtype, bytes)`、`get_media(session_id, path)`、`load_media(session_id, path)`、`load_media_with_cache(session_id, path)`、`delete_media(session_id, path)`、`list_media(session_id?, filter)` 与 `update_media(session_id, path, update)`。`to_media` SHALL 生成唯一 ID 并返回完整路径；`delete_media` 在记录存在而文件已丢失时 SHALL 成功清除记录，两者都不存在时返回 `NotFound`；`update_media` SHALL 支持替换字节与更新子类型，两者都缺省时是空操作。

#### Scenario: Create, inspect, load and delete
- **WHEN** 写入 `image`/`png`/`b"hello"`，随后读取元信息、读取字节、删除、再读取
- **THEN** 元信息大小 5、子类型 `png`，字节为 `b"hello"`，删除后返回 `NotFound`

#### Scenario: Update bytes and subtype
- **WHEN** 把 `b"a"`/`txt` 更新为 `b"abcd"`/`md`
- **THEN** 大小 4、子类型 `md`、读取为 `b"abcd"`

#### Scenario: List filters and scope
- **WHEN** 两个会话共有 `image/png` 10 字节、`image/jpeg` 20 字节、`audio/mp3` 30 字节
- **THEN** 全量为 3 条；按类型 `image` 为 2 条；按子类型 `png` 为 1 条；按最小字节 15 为 2 条；`limit=2` 为 2 条

### Requirement: Media errors are explicit

组件 SHALL 用 `InvalidSessionId`、`InvalidType`、`InvalidPath`、`InvalidId`、`InvalidSubtype`、`NotFound`、`CacheMiss`、`Rejected` 与 `Io` 区分失败原因，不得把校验失败伪装成成功或空结果。

#### Scenario: Invalid identifiers
- **WHEN** 用非 UUID 会话 ID 写入，或用 129 个字符的 ID 构造路径
- **THEN** 分别返回 `InvalidSessionId` 与 `InvalidId`
