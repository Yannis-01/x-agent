## Why

会话会产生图片、音频、视频、普通附件和复杂结构化数据（`application`）。当前没有统一的存放位置、元数据与生命周期管理：路径规则、磁盘配额和内存缓存如果留给各调用方自行实现，会重复落盘、无法统一清理，也无法在重启后枚举。需要由一个组件统一管理会话媒体，并对外提供增删改查列接口。

## What Changes

- 新增 `session-media` 组件（`session_management` L2 下的新组件）：契约放在 `context-management-contracts`，实现放在 `crates/core/plugins/context-management/session-management`，由 `bootstrap` 挂载。
- 统一媒体 URI `//<sid>/<type>/<id>`（就是一个字符串路径）；所有带路径的接口都接收 `session_id`：路径为 `///<type>/<id>` 时用该会话补齐，路径本身已带 `sid` 时原样使用并忽略该参数。`type` 为 `image` / `video` / `audio` / `plain` / `application`，`subtype` 是可选的内容子类型（例如 `png`、`vnd+json`）。
- 媒体统一落在 `<session-data-dir>/media/<type>/<id>`；会话数据目录按 `{config_home}/projects/<sanitized cwd>/<sid>` 解析，已有会话目录优先，只有转录文件时落在转录所在项目下。
- 提供 `get_media`、`load_media`、`load_media_with_cache`、`to_media`、`delete_media`、`list_media`、`update_media` 七个接口，以及 `register_media_space_control`、`register_media_cache_control` 两个策略注册接口。
- 媒体元数据写入每会话的 `<session-data-dir>/media/index.json`；索引缺失或损坏时从媒体文件重建，`list_media` 可在不指定会话时跨会话枚举。
- 空间管控按 `type` / `subtype` 配置上限条数、上限字节数与最长保留时间；注册时、每次写入或更新后以及后台周期任务中执行，按创建时间从最旧开始移除。
- 内存缓存是 `subtype` 级（每个 `(type, subtype)` 桶独立计算上限）：`load_media` 每次都会进入缓存，`load_media_with_cache` 只读缓存、未命中返回 `CacheMiss`；`register_media_cache_control` 可按 `type` / `subtype` 调整上限条数与上限字节数，超出后按最近最少使用淘汰。

非目标：不注册 HTTP 端点（`core-openapi` 没有对应契约）；不改变消息/转录格式；不解析媒体内容（不探测 MIME）；不做跨进程缓存；会话删除时的媒体级联清理留待接入 `session/next/deleted` 后实现。

## Capabilities

### New Capabilities

- `session-media`：媒体路径与类型、会话数据目录解析、落盘布局、元数据索引、增删改查列接口。
- `session-media-space`：按 `type` / `subtype` 的磁盘空间策略，按最旧优先的时间与大小淘汰。
- `session-media-cache`：`subtype` 级内存缓存、`load_media_with_cache` 的命中语义与 LRU 淘汰。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

- `crates/core/contracts/context-management-contracts`：新增 `session/session-media` 与 `service/session-media`，并在 `session/mod.rs`、`session/service/mod.rs` 导出。
- `crates/core/plugins/context-management/session-management`：新增 `codeagent/session_media`、`plugin/codeagent/session_media.rs` 与对应测试；不需要新增 Cargo 依赖（`uuid`、`serde`、`tokio`、`thiserror` 已在依赖表中）。
- `crates/core/bootstrap/src/service/runtime_plugins.rs`：在 `mount_context` 中挂载组件；`config_home` 改为克隆后继续传给会话插件。
- 不改 `core-openapi`、wire DTO、数据库迁移与会话删除路径。
