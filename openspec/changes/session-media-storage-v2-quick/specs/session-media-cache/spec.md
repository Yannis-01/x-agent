## Purpose

规定按会话分桶的内存缓存、关闭清理与失效语义。

## ADDED Requirements

### Requirement: Cache is partitioned by session

缓存 SHALL 按 `(session_id, type, subtype)` 分桶计算上限；默认每个桶 32 条 / 32 MiB，`register_media_cache_control` 注册的 `(type, subtype)` 上限在同一会话内生效。一个会话的淘汰 SHALL NOT 影响其他会话。

#### Scenario: Independent sessions
- **WHEN** 会话 A/B 各加载一条 `image/png`，上限为 1 条
- **THEN** 两个会话各保留一条

### Requirement: Closing a session clears its cache

收到 `session/next/closed` 时 SHALL 清空该会话的全部缓存条目，不影响其他会话。

#### Scenario: Close one session
- **WHEN** A/B 都已加载媒体后关闭 A
- **THEN** A 的 `load_media_with_cache` 为 `CacheMiss`，B 仍命中

### Requirement: Deleting a session purges media

收到 `session/next/deleted` 时 SHALL 删除该会话的 `media` 目录并清空缓存；目录已不存在时 SHALL 视为成功。

#### Scenario: Delete session
- **WHEN** 会话 A 写入媒体后发布删除事件
- **THEN** `media` 目录被删除，再次 `get_media` 返回 `NotFound`
