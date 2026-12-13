## Purpose

规定媒体文件名、文件头、目录即索引、存在性校验与会话内去重。

## ADDED Requirements

### Requirement: Media files are raw payloads

媒体文件 SHALL 位于 `<session-data-dir>/media/<type>/<subtype>-<uuid>`，内容 SHALL 是原始载荷，不得写文件头。`subtype` SHALL 只含 `[A-Za-z0-9._+]`，没有子类型时 SHALL 使用 `unknown`。类型、子类型与 UUID SHALL 从路径得到；大小、创建/更新时间 SHALL 从文件系统元数据得到。

媒体 URI SHALL 为 `session-media://<sid>/<type>/<id>`；省略会话时 SHALL 接受 `session-media:///<type>/<id>` 并由接口的 `session_id` 补齐。解析器 SHALL 只接受 `session-media` scheme；其他 scheme SHALL 返回 `InvalidPath`。旧 `//` / `///` 输入 SHALL 兼容解析，但输出始终为 `session-media://` URI。

#### Scenario: Raw payload
- **WHEN** 写入 `image`/`png`/`b"hello"`
- **THEN** 文件名为 `png-<uuid>`，返回 `session-media://<sid>/image/png-<uuid>`，文件内容恰为 `b"hello"`

#### Scenario: Other URI schemes are rejected
- **WHEN** 解析 `http://example.com/image/pic-1`
- **THEN** 返回 `InvalidPath`

#### Scenario: Invalid filename
- **WHEN** 文件名缺少 `-` 或 UUID 非法
- **THEN** 返回 `Corrupted`

### Requirement: Directory listing is the metadata source

组件 SHALL 通过扫描 `media/<type>/*` 文件并从文件名/文件系统元数据构造元信息来列举媒体，不得维护 `index.json` 或其他索引文件。文件名不合法的文件 SHALL 跳过，不影响其他条目。

#### Scenario: No index file
- **WHEN** 写入任意媒体
- **THEN** 会话目录下不存在 `media/index.json`

### Requirement: Reads validate real file existence

`get_media` SHALL 在读取文件头前校验真实文件存在；文件不存在时 SHALL 返回 `NotFound` 并移除该路径的缓存条目。

#### Scenario: File removed externally
- **WHEN** 媒体已加载进缓存后真实文件被删除，再调用 `get_media`
- **THEN** 返回 `NotFound`，随后 `load_media_with_cache` 返回 `CacheMiss`

### Requirement: Absolute media path

`get_media_absolute_path(session_id, path)` SHALL 使用与 `get_media` 相同的 URI 解析、真实文件存在性校验与文件头校验；通过后 SHALL 返回媒体的绝对文件系统路径。文件不存在时 SHALL 返回 `NotFound`。

#### Scenario: Absolute path
- **WHEN** 写入一条媒体后调用 `get_media_absolute_path`
- **THEN** 返回绝对路径，且该路径指向真实文件

#### Scenario: Missing media
- **WHEN** 对不存在的媒体调用 `get_media_absolute_path`
- **THEN** 返回 `NotFound`

### Requirement: Duplicate content is deduplicated per session

`to_media` SHALL 计算载荷 SHA-256，并在 SQLite 哈希索引中按同一会话、同一 `type`/`subtype` 查找；命中且真实文件仍存在时 SHALL 返回已有路径，不写新文件。去重不得跨会话。

#### Scenario: Same session duplicate
- **WHEN** 同一会话、同类型/子类型写入相同载荷两次
- **THEN** 两次返回同一媒体路径，目录中只有一个文件

#### Scenario: Different sessions are not deduplicated
- **WHEN** 两个会话写入相同载荷
- **THEN** 各自得到独立路径

### Requirement: Hash index entries are cleaned with media

SQLite 哈希索引 SHALL 在媒体更新、删除、空间淘汰和会话删除时同步删除对应条目；`get_media` 发现真实文件不存在时 SHALL 删除条目；周期执行 SHALL 清理指向缺失文件的条目。

#### Scenario: File removed externally
- **WHEN** 媒体文件被外部删除后调用 `get_media`
- **THEN** 返回 `NotFound`，SQLite 中对应条目被删除

#### Scenario: Eviction removes entry
- **WHEN** 空间策略淘汰一条媒体
- **THEN** 文件与 SQLite 条目同时不存在
