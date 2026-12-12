## Purpose

规定按媒体类型与子类型配置的磁盘空间管控，包括上限条数、上限字节、按时间移除与最旧优先的淘汰顺序。

## ADDED Requirements

### Requirement: Space controls are keyed by type and subtype

`register_media_space_control` SHALL 接受 `(type, subtype?)` 与至少一个上限（`max_entries`、`max_bytes`、`max_age`）；`subtype = None` 表示该类型下的全部子类型。三个上限都缺省时 SHALL 返回 `Rejected`。同一 `(type, subtype)` 再次注册 SHALL 替换旧策略。

#### Scenario: Empty policy is rejected
- **WHEN** 注册一个三个上限都为 `None` 的 `image` 策略
- **THEN** 返回 `Rejected`

#### Scenario: Zero entry limit is valid
- **WHEN** 注册一个 `max_entries = 0` 的策略
- **THEN** 注册成功，匹配的条目被执行时全部移除

### Requirement: Enforcement removes oldest media first

策略执行 SHALL 跨会话收集全部匹配条目，先移除创建时间早于 `now - max_age` 的条目，再按创建时间从旧到新移除，直到条数与总字节都不超过上限。执行 SHALL 发生在策略注册时、每次 `to_media` 或 `update_media` 成功之后，以及插件的后台周期任务中。

#### Scenario: Entry limit
- **WHEN** `image/png` 的上限为 2 条，依次写入 3 条
- **THEN** 只剩 2 条，最早写入的条目被移除

#### Scenario: Byte limit
- **WHEN** 上限为 12 字节，依次写入 5、5、5 字节
- **THEN** 只剩 2 条、共 10 字节

#### Scenario: Age limit
- **WHEN** 上限为 50 毫秒，写入后等待 80 毫秒再执行一次
- **THEN** 该条目被移除

### Requirement: Background enforcement is scoped to the plugin generation

插件 SHALL 启动属于本次运行代次的周期任务执行空间策略；没有注册策略时任务 SHALL 直接返回、不扫描磁盘；任务在插件停止时随代次取消，错过的周期不补跑。

#### Scenario: No policy no scan
- **WHEN** 没有注册任何空间策略时后台任务触发
- **THEN** 不读取任何会话目录，也不删除文件
