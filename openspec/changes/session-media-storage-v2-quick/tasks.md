## 1. 文件即事实的媒体存储

- [x] 1.1 Write tests for 文件头与文件名：往返、损坏头、子类型字符集（T1～T4）
- [x] 1.2 Implement 契约调整：`MediaError::Corrupted`、子类型禁止 `-`、API 文档
- [x] 1.3 Write tests for 无索引存储：写入/读取/无索引、存在性校验、列举过滤、去重、更新重命名（T5～T10）
- [x] 1.4 Implement 文件头与无索引存储：`header.rs`、路径/会话目录、CRUD、列举、去重
- [x] 1.5 Write tests for 空间策略：条数/字节/时间淘汰、策略校验（T14～T16）
- [x] 1.6 Implement 空间策略：扫描真实文件、删除并同步缓存、周期任务
- [x] 1.7 Write tests for 会话级缓存：分桶、关闭清理、删除清理（T11～T13）
- [x] 1.8 Implement 会话级缓存：`clear_session`、`purge_session_media`、缓存失效
- [x] 1.9 Write tests for 插件事件接线：关闭/删除事件（T17）
- [x] 1.10 Implement 插件事件订阅：`SessionClosedEvent` / `SessionDeletedEvent`
- [x] 1.11 完成前验证：`openspec validate session-media-storage-v2-quick --strict`、fmt、check、相关测试、clippy
- [x] 1.12 Implement `session.media.get` / `session.media.list`：`core-openapi` 契约与 DTO、插件 v2 路由注册与错误映射（T19、T20）
- [x] 1.13 Implement `get_media_absolute_path`：契约方法、插件实现、存在性与文件头校验、单元测试（T18）
- [x] 1.14 收尾验证：OpenAPI 导出、`openspec validate --strict`、fmt、check、相关测试、clippy
- [x] 1.15 将媒体 URI 改为 `session-media://<sid>/<type>/<id>`：只识别 `session-media` scheme，省略会话用 `session-media:///`，兼容旧 `//` 输入
- [x] 1.16 去掉媒体文件头：文件内容为原始载荷，元数据来自文件名与文件系统；去重改为同大小逐字节比较（8 MiB 阈值）
- [x] 1.17 用 SQLite 保存 SHA-256 哈希索引去重；更新/删除/空间淘汰/会话删除时同步删除条目，并清理指向缺失文件的条目
