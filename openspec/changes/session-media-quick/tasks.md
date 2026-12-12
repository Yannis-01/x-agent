## 1. 会话媒体组件与契约

- [x] 1.1 Write tests for 媒体类型、路径与校验：路径解析/输出、省略会话、非法路径、类型往返、ID 与子类型边界（Test Design T1～T5）
- [x] 1.2 Implement 媒体契约：`MediaType`、`MediaPath`、`MediaMeta`、`MediaFilter`、`MediaUpdate`、`MediaSpaceControl`、`MediaCacheControl`、`MediaError`、`SessionMediaApi` 与 `SessionMediaService`，并在契约 crate 的模块树导出
- [x] 1.3 Write tests for 存储与索引：增删查、更新、列表过滤、会话不存在、索引重建（Test Design T6～T10）
- [x] 1.4 Implement 存储与索引：会话目录解析、落盘布局、`index.json` 读写与重建、增删改查列
- [x] 1.5 Write tests for 空间管控：上限条数、上限字节、按时间移除、策略校验（Test Design T11～T14）
- [x] 1.6 Implement 空间管控：策略注册与替换、跨会话按最旧优先的淘汰、写入/更新/注册时执行与后台周期任务
- [x] 1.7 Write tests for 内存缓存：命中/未命中、条数淘汰、字节淘汰、删除/更新缓存、类型级策略（Test Design T15～T19）
- [x] 1.8 Implement 内存缓存：`subtype` 级分桶、默认上限、LRU 淘汰、`load_media` 每次入缓存与 `load_media_with_cache` 只读缓存
- [x] 1.9 Write tests for 插件生命周期：服务发布、会话目录创建、写入与读取（Test Design T20）
- [x] 1.10 Implement Cordis 适配与 bootstrap 挂载：`SessionMediaPlugin`、周期任务、`mount_context` 接入；登记组件模块与服务
- [x] 1.11 完成前验证：`openspec validate session-media-quick --strict`、`cargo fmt --all`、`cargo check --workspace --all-targets --locked`、相关 `cargo test` 与 `cargo clippy --all-targets --no-deps -- -D warnings`
