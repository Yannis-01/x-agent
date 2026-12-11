# 会话媒体组件详细设计

## Context

状态：仓库里没有会话媒体组件，也没有 `session-media` 契约；消息与转录只保存文本/结构化事件。依据是用户对统一路径 `//<sid>/<type>/<id>`、`<session-data-dir>/media/<type>/` 落盘、增删改查列接口、空间管控与 `subtype` 级内存缓存的描述，以及现有的会话数据布局 `{config_home}/projects/{sanitize_path(cwd)}/{sid}/` 与 Cordis 服务发布方式。阅读顺序：D1～D8 看行为口径，文件结构表看改动位置，Test Design 看测试期望值。

### 横切约定

策略: 自主设计
参考源: 用户需求；现有 `session-management` 的目录布局（`transcript_jsonl/layout.rs`、`session/config.rs`）与 `session-archive` 的组件/契约分层方式。

- 业务代码只改 `crates/core/plugins/context-management/session-management`、`crates/core/contracts/context-management-contracts` 与 `crates/core/bootstrap`；这是用户明确要求的范围。
- 组件沿用 `session_management` L2 的“业务模块 + Cordis 适配”结构：`src/codeagent/session_media/` 放实现，`src/plugin/codeagent/session_media.rs` 只做生命周期与服务发布。
- 契约类型放 `context-management-contracts`；实现与调用方只依赖契约层即可按 `SessionMediaService::NAME` 解析服务。
- 落盘使用 `std::fs`；契约的异步方法通过 `tokio::task::spawn_blocking` 执行磁盘操作，避免阻塞运行时。
- 日志只记会话 ID、类型、ID、字节数与错误分类，不记媒体内容、绝对路径或元数据文本。
- 测试放在 crate 的 `tests/`：单元测试经源模块的 `#[cfg(test)] #[path]` 入口挂载，插件生命周期用例挂进 `tests/plugin.rs`。
- 数值字面量带类型后缀；`u64` / `usize` 运算用 `saturating_*`；生产代码不新增 `unwrap` / `expect`。
- 未实现的行为用 `TODO(session-media): ...` 标注，不返回伪造的成功结果。

### 知识路由

tags: [session, media, storage, cordis]
routed_skills: []

本次不引入新依赖，也不涉及新的异步原语用法；会话内没有可路由的 `rust-*` 技能。PB-A / PB-C 不可用：依据本地源码与用户需求设计。

## Goals / Non-Goals

目标：媒体路径、类型与 ID 在写盘前完成校验；增删改查列接口可用；索引可恢复；按 `type` / `subtype` 的磁盘与内存上限可配置并实际执行；`load_media_with_cache` 只读缓存；组件在 bootstrap 中挂载。

边界：不注册 HTTP 端点；不探测 MIME；不做跨进程缓存或锁（现有单实例数据目录锁已保证单写者）；不在会话删除时级联清理媒体（后续接入 `session/next/deleted`）；不提供媒体转码或缩略图。

## Decisions

### 文件结构

路径缩写仅用于本表：C=`crates/core/contracts/context-management-contracts`，S=`crates/core/plugins/context-management/session-management`，B=`crates/core/bootstrap`。标「新」的文件为新增，其余为现有文件。

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| C/src/session/session-media/{mod,api,types}.rs（新） | 媒体类型、路径、元数据、过滤、更新、策略与 `SessionMediaApi` | D1～D5 | 1.2 |
| C/src/service/session-media/{mod,service}.rs（新） | `SessionMediaService` 槽 | D6 | 1.2 |
| C/src/session/mod.rs、C/src/session/service/mod.rs | 导出媒体契约 | D6 | 1.2 |
| S/src/codeagent/session_media/{mod,path,index,cache,space,session_media}.rs（新） | 目录解析、索引、缓存、空间策略与业务实现 | D1～D5 | 1.2、1.4、1.6、1.8 |
| S/src/plugin/codeagent/session_media.rs（新） | Cordis 适配、服务发布与周期任务 | D6、D8 | 1.10 |
| S/src/codeagent/mod.rs、S/src/plugin/codeagent/mod.rs | 登记新组件 | — | 1.10 |
| S/tests/unit/codeagent/session_media/*.rs（新） | 路径/索引/缓存/空间策略单元测试 | Test Design T1～T19 | 1.1、1.3、1.5、1.7 |
| S/tests/plugin/session_media.rs（新）、S/tests/plugin.rs | 插件生命周期与服务发布 | Test Design T20 | 1.9、1.10 |
| B/src/service/runtime_plugins.rs | 挂载组件并克隆 `config_home` | D6 | 1.10 |

### D1. 路径、类型与标识

媒体路径对调用方就是一个字符串 URI，统一为 `//<sid>/<type>/<id>`。所有带路径的 API 都有 `session_id` 参数；解析规则：

1. `path` 以 `///<type>/<id>` 形状传入时，用接口的 `session_id` 补齐成 `//<sid>/<type>/<id>`；此时 `session_id` 必须是 UUID 形状，否则返回 `InvalidSessionId`。
2. `path` 本身已经是 `//<sid>/<type>/<id>` 时原样使用，接口的 `session_id` 参数被忽略（即使它与路径里的 `sid` 不同）。
3. 其他形状返回 `InvalidPath`；补齐或原样使用后必须能去掉 `//` 并按 `/` 切成恰好三段，`sid` 必须是 UUID 形状，否则返回 `InvalidSessionId`。
4. `type` 只接受小写 `image`、`video`、`audio`、`plain`、`application`，大小写不敏感地解析后统一按小写输出；其他值返回 `InvalidType`。
5. `id` 只允许 `[A-Za-z0-9_-]`，长度 1～128；空值或含其他字符返回 `InvalidId`。生成的 ID 是 UUID v4，天然满足该字符集。
6. `Subtype` 可选：去掉首尾空白后为空表示没有子类型；非空只允许 `[A-Za-z0-9._+-]`，长度 1～64，否则返回 `InvalidSubtype`。

`MediaPath` 是字符串 URI 的包装类型（公开的 `String` 字段）；契约层不提供访问方法，core 通过 `path.rs` 的解析结果 `ParsedMediaPath` 取得会话、类型与 ID。存储与索引中只保存完整路径，避免同一个路径在不同调用方指向不同文件。

契约层只声明 `MediaType`、`MediaPath`（字符串包装）、`MediaMeta`、`MediaFilter`、`MediaUpdate`、两个策略结构与 `MediaError`，不包含任何解析、校验、过滤或路径构造实现；这些实现以自由函数放在 core 的 `codeagent/session_media/path.rs`，由插件 crate 的 `impl SessionMediaApi for SessionMedia` 调用。

### D2. 会话数据目录与落盘布局

组件配置给出 `config_home`，根是 `{config_home}/projects`（与会话、转录一致）。会话数据目录按以下顺序解析：

1. 枚举 `{projects}/*/{sid}`，取存在的目录。
2. 同项目下没有会话目录但有 `{projects}/*/{sid}.jsonl` 转录时，目标目录为 `{project}/{sid}`（写入时创建）。
3. 多个候选按目录/转录的修改时间取最新，时间相同取路径字典序最大者，保证结果确定。
4. 没有任何候选返回 `NotFound`；非法会话 ID 在扫描前返回 `InvalidSessionId`。

媒体文件：`<session-data-dir>/media/<type>/<id>`。索引：`<session-data-dir>/media/index.json`。`to_media` 生成新 ID，创建类型目录后写入字节，再更新索引；文件与索引都写在同一个进程锁内。

### D3. 元数据索引与增删改查列

索引是 `{"version":1,"entries":[...]}`，每项含 `type`、`id`、`subtype`、`size_bytes`、`created_at_ms`、`updated_at_ms`。写入采用临时文件 + 重命名；目标存在且重命名失败时先删除目标再重试一次（Windows 语义）。

读取索引时：文件可解析就直接使用；不存在或不可解析就从媒体目录重建（逐个类型目录下的普通文件，`subtype` 为空，时间取文件修改时间）。因此索引丢失不会让媒体不可读。

接口语义：

- `to_media(session_id, type, subtype, bytes)`：生成 ID 并写入，返回完整路径；会话目录不存在返回 `NotFound`。
- `get_media(session_id, path)`：优先查索引；索引没有但文件存在时按文件元数据合成一条元信息（`subtype = None`），不写回索引。
- `load_media(session_id, path)`：读取完整字节，并把这次读取放进内存缓存。
- `load_media_with_cache(session_id, path)`：只查内存缓存，命中返回字节并刷新最近使用时间，未命中返回 `CacheMiss`，不读磁盘。
- `delete_media(session_id, path)`：删除文件与索引项；索引有记录而文件已不在时仍删除记录并返回成功；两者都没有返回 `NotFound`。
- `list_media(Some(sid), filter)`：只列该会话；`None` 时列全部会话（`{projects}/*/*/media`）。排序为创建时间降序、路径字符串升序；`limit` 截断。过滤条件：类型、子类型（精确匹配）、创建时间区间、字节数区间。
- `update_media(session_id, path, update)`：`bytes` 存在时重写文件并更新大小与 `updated_at`；`subtype` 存在时更新子类型；两者都缺省时是不做修改的空操作。更新后同样触发空间策略。

### D4. 空间管控

`MediaSpaceControl` 按 `(type, subtype)` 描述一个磁盘空间策略：`subtype = None` 表示该类型下全部子类型；`max_entries`、`max_bytes`、`max_age` 至少给出一个，否则注册返回 `Rejected`。同一 `(type, subtype)` 再次注册时替换旧策略。

执行顺序：

1. 收集磁盘上所有匹配策略的条目（跨会话，按完整路径去重）。
2. 先移除创建时间早于 `now - max_age` 的条目。
3. 余下按创建时间从旧到新排列；只要条数超过 `max_entries` 或总字节超过 `max_bytes`，就逐个移除最旧的条目，直到两个上限都满足。

触发点：注册策略时立即执行一次；`to_media` 与 `update_media` 成功后各执行一次；插件再启动一个后台周期任务（默认 10 分钟）处理只按时间过期、期间没有写入的媒体。周期任务的周期可由测试配置缩短，任务随插件运行代次取消，错过的周期不补跑。

### D5. 内存缓存

缓存按 `(type, subtype)` 分桶，每个桶独立计算上限。有效上限的优先级：精确 `(type, subtype)` 的缓存策略、该类型的 `subtype = None` 策略、默认策略（32 条 / 32 MiB）。`register_media_cache_control` 注册时替换同一 `(type, subtype)` 的旧策略，并立即按新上限裁剪。

`load_media` 每次成功读取都会插入或更新缓存（刷新最近使用时间），这是缓存唯一的填充入口。条目按单调递增的访问序号做 LRU：某桶的条数或字节数超出上限时，反复移除该桶中最近使用时间最早的条目，直到满足上限。单条媒体大于上限时插入后马上被淘汰，这是允许的结果。

`load_media_with_cache` 命中时刷新最近使用时间；`delete_media` 与 `update_media` 都从缓存移除对应路径（修改后要重新 `load_media` 才会再次进入缓存）。

### D6. 装配

`SessionMediaPlugin` 的配置是 `SessionMediaConfig { config_home, enforce_interval }`：`config_home` 默认取 `session::config::config_home()`，`enforce_interval` 为 `None` 时用默认周期。插件不声明任何必需依赖，`apply` 中构造 `SessionMedia`、启动周期任务并发布 `SessionMediaService`。

`mount_context` 在会话服务发布之后挂载本组件，`config_home` 克隆后继续传给会话插件。挂载位置不依赖其他组件，放在标签/归档之后、历史/备份之前即可。

### D7. 错误口径

| 错误 | 触发 |
|---|---|
| `InvalidSessionId` | 会话 ID 不是 UUID 形状 |
| `InvalidType` | 类型名不在五个类型内 |
| `InvalidPath` | 路径不是 `//<sid>/<type>/<id>` 形状 |
| `InvalidId` | ID 为空、超长或含非法字符 |
| `InvalidSubtype` | 子类型超长或含非法字符 |
| `NotFound` | 会话目录、媒体文件或索引项不存在 |
| `CacheMiss` | `load_media_with_cache` 未命中 |
| `Rejected` | 策略没有给出任何上限 |
| `Io` | 读写、创建目录、索引持久化失败 |

### D8. 后台任务

后台任务只调用 `enforce_space`：没有注册任何空间策略时直接返回，不扫描磁盘。任务启动后先等一个周期再执行（注册时已立即执行过一次），之后按周期执行；使用 `MissedTickBehavior::Skip`，系统休眠错过的周期不补跑。

## Test Design

期望值在写测试前锁定为字面量。会话 ID 固定使用 `11111111-1111-4111-8111-111111111111`；会话目录在临时目录下手动创建为 `{config_home}/projects/project-{n}/{sid}`。

| 编号 | 场景 | 输入 | 期望 |
|---|---|---|---|
| T1 | 字符串路径解析与输出 | `//11111111-1111-4111-8111-111111111111/image/pic-1` | 类型 `Image`、ID `pic-1`；`as_str()` 与 `to_string()` 与原值相同 |
| T2 | 省略会话与忽略参数 | `///audio/voice-1` 配会话 A；`//会话 B/audio/voice-1` 配会话 A | 前者变成 `//会话 A/audio/voice-1`；后者保留会话 B，参数被忽略 |
| T3 | 非法路径 | `image/pic`、`//sid/unknown/x`、`//sid/image/..`、`//sid/image/` | 依次返回 `InvalidPath`、`InvalidType`、`InvalidId`、`InvalidPath` |
| T4 | 类型往返 | 五个类型、`"Image"`、`"unknown"` | 五个类型 `as_str` 再 `parse` 得到自身；`"Image"` 解析为 `Image`；`"unknown"` 返回 `InvalidType` |
| T5 | ID 与子类型校验 | 128 个 `a`、129 个 `a`、`"vnd+json.1"`、`"a/b"`、空子类型 | 前两者依次 `Ok`、`InvalidId`；`"vnd+json.1"` 为 `Some`；`"a/b"` 为 `InvalidSubtype`；空子类型规范化为 `None` |
| T6 | 增删查与落盘 | `to_media`（`image`/`png`/`b"hello"`）→ `get_media` → `load_media` → `delete_media` → `get_media` | 路径含会话与类型；元信息大小 5、子类型 `png`；字节为 `b"hello"`；文件位于 `<session dir>/media/image/<id>`；删除后 `NotFound` 且文件不存在 |
| T7 | 更新 | 写入 `b"a"`、子类型 `txt`，再更新为 `b"abcd"`、子类型 `md`；随后空更新 | 大小 4、子类型 `md`、读取为 `b"abcd"`；空更新不改变字段 |
| T8 | 列表过滤 | 两个会话共 3 条：`image/png` 10 字节、`image/jpeg` 20 字节、`audio/mp3` 30 字节 | 全量 3 条；`type=image` 2 条；`subtype=png` 1 条；`min_size=15` 2 条；`limit=2` 2 条 |
| T9 | 会话不存在 | 非法 UUID、没有目录的合法 UUID | 依次 `InvalidSessionId`、`NotFound` |
| T10 | 索引重建 | 写入一条后删除 `media/index.json`，再 `get_media`、`list_media` | `get_media` 成功且 `subtype` 为 `None`；列表仍包含该条 |
| T11 | 空间上限条数 | `image/png` 注册 `max_entries = 2`，写入 3 条 | 剩下 2 条，最早写入的那条被移除 |
| T12 | 空间上限字节 | `max_bytes = 12`，依次写入 5、5、5 字节 | 剩下 2 条、共 10 字节，第一条被移除 |
| T13 | 按时间移除 | `max_age = 50ms`，写入后等 80ms，再触发一次执行 | 该条被移除 |
| T14 | 策略校验 | 三个上限都为 `None`；`max_entries = 0` | 前者 `Rejected`；后者是合法策略（上限为零会清空匹配项） |
| T15 | 缓存命中/未命中 | 写入后先 `load_media_with_cache`，再 `load_media`，再 `load_media_with_cache` | 第一次 `CacheMiss`；之后两次字节一致 |
| T16 | 缓存条数淘汰 | `image/png` 缓存上限 1 条，写入并加载两条 | 先加载的那条变为 `CacheMiss`，后加载的命中 |
| T17 | 缓存字节淘汰 | 缓存上限 10 字节，依次加载 6 字节和 6 字节 | 第一条 `CacheMiss`，第二条命中 |
| T18 | 删除与更新缓存 | 加载后删除；另加载一次后更新字节 | 删除后 `CacheMiss`；更新后命中新字节 |
| T19 | 类型级缓存策略 | `image`（`subtype = None`）上限 1 条，`image/png` 与 `image/jpeg` 各加载一条 | 精确策略不存在时按类型级策略合并计算，先加载的 `CacheMiss` |
| T20 | 插件发布 | 挂载 `SessionMediaPlugin` 后解析 `SessionMediaService`，创建会话目录并调用 `to_media` / `load_media` | 服务可解析；`SessionMediaService::NAME` 为 `codeagent.context.session-media`；写入与读取成功 |
