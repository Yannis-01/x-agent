## Why

上一版 `session-media` 用每会话的 `media/index.json` 保存元数据，带来了三个问题：索引与真实文件可能不一致（文件被外部删除后索引仍在）、索引重建会丢失 `subtype` 导致策略失效、以及为了索引引入额外的读改写与锁。媒体本身应该以“文件即事实”的方式存在：文件名带 `subtype` 与 ID，文件头保存必要信息，列举目录即可得到全部媒体。缓存也应该按会话隔离，在 `session/next/closed` 时清空该会话的缓存，避免关闭的会话继续占用内存。

## What Changes

- 删除 `media/index.json` 与整个索引层；媒体文件统一为 `<session-data-dir>/media/<type>/<subtype>-<uuid>`，文件内容就是原始载荷，不写文件头；类型/子类型/UUID 来自路径，大小与时间来自文件系统元数据。
- 媒体 URI 统一为 `session-media://<sid>/<type>/<id>`，省略会话时用 `session-media:///<type>/<id>`；只识别 `session-media` scheme，旧 `//` 输入做兼容解析但不作为输出。
- 读取元数据只读文件头；`get_media` 必须校验真实文件存在，文件不存在时返回 `NotFound` 并清掉该路径的缓存条目。
- 列举媒体改为扫描类型目录，不再依赖索引；损坏的文件头跳过并记录日志。
- 空间策略改为扫描真实文件并按文件头中的创建时间淘汰；淘汰文件时同步移除缓存；不再需要更新索引。
- 内存缓存按会话分桶：同一会话内按 `(type, subtype)` 计算上限；`session/next/closed` 清空该会话缓存；`session/next/deleted` 删除该会话的媒体目录并清空缓存。
- 同一会话目录内按 SHA-256 在 SQLite 哈希索引中去重：相同内容只保留一份，`to_media` 返回已有路径；删除、更新、空间淘汰与会话删除时同步删除索引条目。
- `update_media` 在修改 `subtype` 时重命名文件（文件名中的 `subtype` 变化），返回新的媒体路径。
- 新增 `get_media_absolute_path(session_id, path)`：校验真实文件与文件头后返回媒体的绝对文件系统路径。
- 新增两个 v2 HTTP 端点：`session.media.list`（`GET /session/{sessionID}/media`）与 `session.media.get`（`GET /session/{sessionID}/media/{type}/{mediaID}`），只返回元信息。

非目标：不改变 `MediaPath` 的对外字符串 URI 形态；HTTP 不提供媒体字节下载；不做跨进程文件锁或原子写（按现有单实例数据目录约定）；不迁移旧版 `index.json` 数据（该功能尚未在生产使用）。

## Capabilities

### New Capabilities

- `session-media-storage`：文件名格式、文件头、目录即索引、读取校验与去重。
- `session-media-cache`：按会话分桶的 `subtype` 级缓存与关闭清理。
- `session-media-lifecycle`：`session/next/closed` 与 `session/next/deleted` 的缓存/媒体清理。

### Modified Capabilities

- `session-media`：删除索引相关行为，`get_media` 增加存在性校验，`update_media` 支持重命名。

## Impact

- `crates/core/plugins/context-management/session-management/src/codeagent/session_media`：删除 `index.rs`，新增 `header.rs`，重写 `session_media.rs`、`cache.rs`、`space.rs` 与测试。
- `crates/core/contracts/context-management-contracts`：`MediaError` 增加 `Corrupted`；子类型校验不再允许 `-`（文件名分隔符）；API 文档更新。
- `crates/core/plugins/context-management/session-management/src/plugin/codeagent/session_media.rs`：订阅 `SessionClosedEvent` 与 `SessionDeletedEvent`。
- 不改 `bootstrap` 的挂载位置与 `core-openapi`。
