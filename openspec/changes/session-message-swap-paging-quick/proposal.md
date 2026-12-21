# 会话消息 swap 分页存储与增量重放

## 问题

会话打开把整份 JSONL 解析成 `Value`/`EntryRecord` 列表并全量重放；消息正文在视图、操作历史、查询结果和 `/message` 响应缓冲中被多次复制；dead 消息继续驻留内存。实测 100MiB 会话峰值 RSS 达 1GB、1GiB 会话加载和热 `/message` 达几十秒。

## 方案

- 使用固定大小 swap 段文件 + `memmap2` 映射缓存保存 rmp-serde MessagePack 编码的消息正文，默认 8MiB/段、每会话 32MiB mmap 缓存预算；活跃段在内存构建，封存段按预算映射与淘汰。
- 会话视图与操作历史只保存槽位引用（页/偏移/hash/flags/紧凑 ViewOp），不保存消息正文或 clone 的消息对象；内存中消息正文只存在一份。
- 冷启动允许一次流式全量重放（不引入 sidecar，不保留整份记录数组，不二次全文件扫描）；单进程内追加与 op 只增量更新槽位视图，dead 数据页换出并在 revert/replace/history 需要时从 swap 文件加载。
- `/message` 基于槽位快照逐页解码并流式写出 HTTP chunks，不克隆整份视图、不构造完整响应缓冲。
- 模型请求是唯一允许整体临时物化 `Vec<Message>` 的场景；外部 contracts API 与响应 JSON 语义不变。

## 范围

只修改 `crates/core/plugins/context-management/session-management` 及依赖清单；新增设计/计划文档与 openspec 变更。
