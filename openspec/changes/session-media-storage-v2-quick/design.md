# 会话媒体存储 v2 详细设计

## Context

状态：上一版已合入，使用 `media/index.json` 保存元数据。用户要求去掉索引、按目录列举文件、每个文件带数据头、文件名使用 `subtype-uuid`、按会话做缓存并在关闭时清空、同一会话内按内容去重、`get_media` 校验真实文件。依据是用户逐条反馈与现有 `session_media` 实现。阅读顺序：D1～D8 看行为口径，文件结构表看改动位置，Test Design 看测试期望值。

### 横切约定

策略: 自主设计
参考源: 用户反馈；上一版 `session-media-quick` 的契约与实现；现有 Cordis `SessionClosedEvent` / `SessionDeletedEvent` 的 observer 用法。

- 业务代码只改 `context-management` 与 `bootstrap`；本变更不新增依赖（`sha2`、`uuid`、`serde`、`tokio` 已在依赖表）。
- 契约层只声明类型与 trait；解析、校验、文件头编解码、去重、缓存与淘汰全部在 core 的 `codeagent/session_media` 中实现。
- 媒体文件是唯一事实来源：目录列举即列表，文件头即元数据，不再维护索引。
- 日志只记会话 ID、类型、ID、错误分类；不记媒体内容、绝对路径或文件头原文。
- 测试放在 crate 的 `tests/`；插件生命周期用例挂进 `tests/plugin.rs`。
- 数值字面量带类型后缀；生产代码不新增 `unwrap` / `expect`。

### 知识路由

tags: [session, media, storage, cordis]
routed_skills: []

本次不引入新依赖；无 `rust-*` 技能可路由。

## Goals / Non-Goals

目标：删除索引；文件名与文件头稳定；列举/读取/更新/删除只依赖真实文件；`get_media` 校验存在；缓存按会话隔离并在关闭时清空；同会话内容去重；空间策略扫描真实文件并同步缓存。

边界：不做跨进程锁、原子写、fsync；不迁移旧索引；不改 `bootstrap` 挂载位置；HTTP 端点只做元信息读取，不提供媒体字节下载。

## Decisions

### 文件结构

C=`crates/core/contracts/context-management-contracts`，S=`crates/core/plugins/context-management/session-management`。标「新」为新增。

| 文件 | 职责 | 归属任务 |
|---|---|---|
| C/src/session/session-media/types.rs | `MediaError::Corrupted`；子类型字符集调整 | 1.2 |
| C/src/session/session-media/api.rs | 接口文档补充存在性校验、重命名、去重与绝对路径接口 | 1.2 |
| O/src/v2/session/session_media.rs（新，O=`crates/core/contracts/core-openapi`） | `session.media.get` / `session.media.list` 契约与 DTO | 1.10 |
| O/Cargo.toml | 增加 `serde` derive 依赖 | 1.10 |
| S/src/codeagent/session_media/path.rs | 路径/文件名校验、会话目录解析 | 1.4 |
| S/src/codeagent/session_media/session_media.rs | 无索引 CRUD、去重、列举、空间执行 | 1.4、1.6 |
| S/src/codeagent/session_media/cache.rs | 会话分桶缓存、关闭清理 | 1.8 |
| S/src/codeagent/session_media/space.rs | 策略校验与周期任务 | 1.6 |
| S/src/plugin/codeagent/session_media.rs | 订阅关闭/删除事件 | 1.10 |
| S/src/plugin/codeagent/session_media_http.rs（新） | 注册 v2 媒体端点并做 DTO 映射 | 1.10 |
| S/Cargo.toml | 增加 `core-openapi` 路径依赖 | 1.10 |
| S/tests/unit/codeagent/session_media/*（改/新） | 文件名/URI、存储、缓存、空间、生命周期测试 | 1.1～1.9 |
| S/tests/plugin/session_media.rs | 事件接线与落盘 | 1.9、1.10 |

### D1. 文件名与原始载荷

媒体文件：`<session-data-dir>/media/<type>/<subtype>-<uuid>`。

媒体 URI：`session-media://<sid>/<type>/<id>`；省略会话时写 `session-media:///<type>/<id>`，由接口的 `session_id` 补齐。解析器只识别 `session-media` scheme，其他 scheme（如 `http`、`file`）原样拒绝，不会与其他 URI 路径混用；旧格式 `//...` / `///...` 仅作为输入兼容，输出始终是新 URI。

- `type` 目录名取 `image` / `video` / `audio` / `plain` / `application`。
- `subtype` 允许 `[A-Za-z0-9._+]`，长度 1～64，不允许 `-`（`-` 是文件名分隔符）；没有子类型时文件名使用 `unknown`。
- `uuid` 是 UUID v4 的规范字符串（36 字符）。
- 文件内容就是原始载荷，不写文件头；Read、`cat`、`read_image` 拿到真实路径即可直接使用。
- 类型来自目录名，子类型与 UUID 来自文件名；大小、创建/更新时间来自 `fs::metadata`（`created()` 不可用时回退 `modified()`）。

### D2. 目录即索引

不再有 `index.json`，也没有文件头。`list_media` 扫描 `media/<type>/*`，从文件名与文件系统元数据构造 `MediaMeta`；文件名不合法的文件跳过。`get_media` 用 `fs::metadata` 校验文件存在；文件不存在返回 `NotFound`，同时移除该路径的缓存条目。

`MediaMeta` 只保留路径、类型、子类型、载荷字节数、创建与更新时间。

### D3. 去重

`to_media` 计算载荷 SHA-256，在该会话的 SQLite 哈希索引中查找同 `type`/`subtype`/哈希的记录；命中且真实文件仍存在（大小一致）时直接返回已有路径，不写新文件。去重范围严格限制在同一个会话目录内，不跨会话；不同 `type` 或 `subtype` 不合并。索引记录与实际文件不一致时删除记录并继续查找。

### D4. 更新与删除

- `update_media` 的 `bytes` 存在时重写载荷并更新大小与 `updated_at`；`subtype` 存在时规范化后重命名文件为新的 `<subtype>-<uuid>`，返回新的路径。
- 两者都缺省时是不做修改的空操作，直接返回当前元信息。
- 删除只删除真实文件；文件不存在返回 `NotFound`。删除后移除缓存条目，并尝试清理空的类型/媒体目录（忽略失败）。

### D5. 空间策略

`MediaSpaceControl` 语义不变：按 `(type, subtype)` 匹配，`subtype = None` 匹配该类型全部子类型；至少给出 `max_entries`、`max_bytes`、`max_age` 之一。执行时扫描全部会话的真实文件，按文件名得到子类型、按文件系统元数据得到创建时间/载荷大小，先移除过期条目，再按创建时间从旧到新移除，直到条数与字节都不超限。删除文件时同步移除缓存。

### D6. 缓存按会话隔离

缓存条目仍以完整 `MediaPath` 为键，但裁剪按 `(session_id, type, subtype)` 分桶：每个会话的每个子类型独立计算上限，默认 32 条 / 32 MiB。`register_media_cache_control` 仍注册全局的 `(type, subtype)` 上限；同一会话内共享该上限。

`session/next/closed` 时清空该会话的全部缓存条目；`session/next/deleted` 时删除该会话的 `media` 目录并清空缓存。`get_media` 发现文件不存在时也会移除对应缓存条目；`delete_media` 与空间淘汰同样移除缓存。

### D7. 事件接线

`SessionMediaPlugin::apply` 在发布服务后订阅两个普通事件：

- `SessionClosedEvent`：`media.clear_session_cache(&payload.session_id)`。
- `SessionDeletedEvent`：`media.purge_session_media(&payload.session_id).await`。

订阅失败返回 `ResourceError`，插件不进入 active。两个监听都使用 `ListenerOptions::global()`，与会话生命周期事件的作用域一致。

### D8. 错误口径

`Corrupted(String)` 只用于文件名不符合 `subtype-uuid` 形状；`NotFound` 同时表示会话目录或媒体文件不存在。其余错误保持：`InvalidSessionId`、`InvalidType`、`InvalidPath`、`InvalidId`、`InvalidSubtype`、`CacheMiss`、`Rejected`、`Io`。

### D9. HTTP 端点

只注册两个 v2 端点，均要求 `sessions:read` scope，入参与响应形状来自 `core-openapi`：

- `GET /api/v2/session/{session_id}/media`（`session.media.list`）：查询参数 `type`、`subtype`、`limit`；返回 `{items: [SessionMediaItem]}`。`type` 非法或 `limit <= 0` 返回 400。
- `GET /api/v2/session/{session_id}/media/{media_type}/{media_id}`（`session.media.get`）：返回单条元信息。路径里的 `media_type` / `media_id` 组成 `session-media://<sid>/<type>/<id>`；非法值 400，不存在 404，其余 500。

端点只返回元信息，不返回媒体字节；`get_media_absolute_path` 供进程内调用方拿到真实文件路径。`HttpServerService` 是可选依赖，缺席时只发布服务。

### D10. 绝对路径接口

`SessionMediaApi::get_media_absolute_path(session_id, path)` 与 `get_media` 使用同一解析、存在性校验与错误口径；通过后返回 `std::path::absolute` 得到的绝对路径。文件不存在时返回 `NotFound` 并清理该路径缓存。

### D11. SQLite 哈希索引与条目清理

`<config_home>/media.db` 保存媒体哈希索引表 `media_entries`（`path` 主键、`file_path`、`session_id`、`type`、`subtype`、`id`、大小、SHA-256、时间），只用于去重与清理，不作为读取元数据的来源。

写入时插入/替换条目；`update_media` 在路径变化时删除旧条目再插入新条目；`delete_media` 删除条目；空间淘汰删除文件后同步删除条目；`purge_session_media` 按会话删除全部条目；`get_media`/`get_media_absolute_path` 发现文件不存在时删除条目；周期执行前扫描索引并删除指向缺失文件的条目。数据库打开或建表失败按启动失败处理。

## Test Design

| 编号 | 场景 | 输入 | 期望 |
|---|---|---|---|
| T1 | URI 与原始载荷 | 类型 `image`、子类型 `png`、载荷 `b"hello"` | `to_media` 返回 `session-media://<sid>/image/png-<uuid>`；文件内容就是 `b"hello"` |
| T2 | 文件名 | 子类型 `png`/`None`、UUID | 文件名分别为 `png-<uuid>`、`unknown-<uuid>`；解析回子类型与 UUID |
| T3 | 非法文件名 | 缺少 `-`、UUID 非法、子类型非法 | 返回 `Corrupted` 或 `InvalidSubtype` |
| T4 | 子类型字符集 | `vnd+json.1`、`a-b`、空串 | 前两者分别 `Ok`、`InvalidSubtype`；空串规范化为 `None` |
| T5 | 写入与读取 | `to_media`（`image`/`png`/`b"hello"`）→ `get_media` → `load_media` | 文件位于 `media/image/png-<uuid>`；元信息大小 5、子类型 `png`；载荷为 `b"hello"` |
| T6 | 无索引 | 写入后检查会话目录 | 不存在 `media/index.json` |
| T7 | 存在性校验 | 写入并 `load_media` 后删除真实文件，再 `get_media`、`load_media_with_cache` | `get_media` 为 `NotFound`；缓存条目被清除，`load_media_with_cache` 为 `CacheMiss` |
| T8 | 列举与过滤 | 两个会话共 3 条不同类型/子类型/大小 | 全量 3 条；类型、子类型、最小字节、`limit` 过滤结果符合预期 |
| T9 | 去重 | 同一会话同类型/子类型写入相同载荷两次；另一会话写入相同载荷 | 前两次返回同一路径且 SQLite 只有 1 条；另一会话得到不同路径，共 2 条 |
| T10 | 更新 | 写入 `b"a"`/`txt`，更新为 `b"abcd"`/`md` | 大小 4、子类型 `md`、读取为 `b"abcd"`；路径文件名变为 `md-<uuid>` |
| T11 | 缓存分桶 | 会话 A/B 各加载一条，`image/png` 上限 1 条 | 两个会话各保留一条，互不淘汰 |
| T12 | 关闭清理 | 会话 A/B 加载后触发 `SessionClosedEvent(A)` | A 的 `load_media_with_cache` 为 `CacheMiss`，B 仍命中 |
| T13 | 删除清理 | 会话 A 写入媒体后触发 `SessionDeletedEvent(A)` | `media` 目录被删除；再次 `get_media` 为 `NotFound` |
| T14 | 空间条数/字节 | 上限 2 条；上限 12 字节，5/5/5 字节 | 分别剩 2 条与 10 字节，最旧条目被删除 |
| T15 | 按时间淘汰 | `max_age = 50ms`，写入后等 80ms 执行 | 条目被删除 |
| T16 | 策略校验 | 三个上限都为空、`max_entries = 0` | 前者 `Rejected`，后者合法并清空匹配项 |
| T17 | 插件事件接线 | 挂载插件并发布关闭/删除事件 | 服务发布成功，缓存/目录按 T12、T13 清理 |
| T18 | 绝对路径 | 写入媒体后调用 `get_media_absolute_path`；再对不存在的 ID 调用 | 返回绝对路径且文件存在；缺失返回 `NotFound` |
| T19 | HTTP 列表/读取 | 挂载假 HTTP 服务，请求 `GET /api/v2/session/{sid}/media` 与 `/media/image/<id>` | 200，列表 1 条，读取的 `path`/`type`/`size_bytes` 正确 |
| T20 | HTTP 错误 | 列表 `?type=unknown` | 400 |
| T21 | 索引清理 | 写入后删除文件再 `get_media`；空间淘汰；删除会话 | SQLite 对应条目被删除 |
