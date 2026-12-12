## Purpose

规定 `subtype` 级内存缓存的写入、读取与淘汰语义。

## ADDED Requirements

### Requirement: Loads populate an in-memory subtype cache

`load_media` SHALL 在每次成功读取后把字节放入内存缓存，并按 `(type, subtype)` 分桶计算上限。有效上限 SHALL 依次取精确 `(type, subtype)` 策略、该类型 `subtype = None` 策略、默认策略（32 条 / 32 MiB）。`register_media_cache_control` SHALL 替换同一 `(type, subtype)` 的旧策略并立即裁剪。

#### Scenario: Cache miss before load
- **WHEN** 媒体已存在但从未 `load_media`，直接调用 `load_media_with_cache`
- **THEN** 返回 `CacheMiss`

#### Scenario: Cache hit after load
- **WHEN** 先 `load_media`，再 `load_media_with_cache`
- **THEN** 返回相同字节

### Requirement: Cache evicts least recently used entries

某个 `(type, subtype)` 桶的条数或字节数超过有效上限时，缓存 SHALL 反复移除该桶中最近使用时间最早的条目，直到满足上限；单条媒体大于字节上限时 SHALL 在插入后立即被淘汰。删除或更新媒体 SHALL 从缓存移除对应条目；只有 `load_media` 会重新填充缓存。

#### Scenario: Entry limit eviction
- **WHEN** `image/png` 的缓存上限为 1 条，依次加载两条媒体
- **THEN** 先加载的那条变为 `CacheMiss`，后加载的命中

#### Scenario: Byte limit eviction
- **WHEN** 缓存上限为 10 字节，依次加载 6 字节和 6 字节
- **THEN** 第一条 `CacheMiss`，第二条命中

#### Scenario: Delete invalidates the cache
- **WHEN** 加载一条媒体后删除它，再调用 `load_media_with_cache`
- **THEN** 返回 `CacheMiss`

#### Scenario: Type-wide policy aggregates subtypes
- **WHEN** 只注册 `image`（`subtype = None`）上限 1 条，依次加载 `image/png` 与 `image/jpeg`
- **THEN** 先加载的那条 `CacheMiss`，它们按同一类型级上限合并计算
