## ADDED Requirements

### Requirement: 分页消息存储与单副本内存

会话消息正文 SHALL 存储于固定大小 swap 段文件 + `memmap2` 映射缓存（默认 8MiB/段、每会话 32MiB 缓存预算），段内以二进制编码消息；视图、操作历史与索引 SHALL 只存槽位引用元数据，不得在内存中保有第二份持久消息正文。只有请求处理或模型请求期间 SHALL 允许临时解码 `Message` 副本并在处理后释放。不在当前视图中的消息页 SHALL 换出到 swap 文件，后续需要时从 swap 文件加载。

#### Scenario: 100MiB 会话常驻内存
- **WHEN** 打开并热读 100MiB 会话
- **THEN** 服务进程峰值 RSS 不超过 150MiB，消息正文只有一份分页编码存储

#### Scenario: dead 消息换出与按需加载
- **WHEN** replace/delete 将槽位移出当前视图后 query 历史修订
- **THEN** 仅含 dead 槽位的页成为冷页，需要时从 swap 文件加载且不读 JSONL

### Requirement: 冷启动流式全量重放

冷启动 SHALL 通过流式 batch 读取一次 JSONL 完成全量重放，不得在内存保留整份 `EntryRecord`/`Value` 列表，不得引入 sidecar index 文件；已登记会话的 `get_session` 与 hook 回调不得触发二次全文件摘要扫描。单进程内追加和 op SHALL 只增量更新槽位视图与操作历史，不得再次触发全量重放。

#### Scenario: 1GiB 冷启动
- **WHEN** release 构建冷启动打开 1GiB 会话
- **THEN** 建立索引/视图/分页耗时不超过 5s，且只发生一次全量重放

#### Scenario: 单进程增量
- **WHEN** 会话打开后执行 append/replace/delete/rewind 或查询
- **THEN** 不读取整份 JSONL、不触发全量重放，只增量修改槽位视图

### Requirement: /message 流式输出

`GET /message` SHALL 基于槽位快照逐页加载/解码消息并流式写出 HTTP chunks，不得克隆整份消息列表或构造完整响应字节缓冲；合并同 `info.id`、`parentID`、tool_result 状态、mute/边界过滤与既有响应语义 SHALL 保持一致。

#### Scenario: 1GiB 热 /message
- **WHEN** release 构建热读 1GiB 会话的 `/message`
- **THEN** TTFB 不超过 200ms，流式输出期间内存峰值有界且不随响应大小增长

#### Scenario: 跨 chunk 响应等价
- **WHEN** 用不同 chunk 大小输出包含文本、推理、工具、附件、同 id 合并消息的响应
- **THEN** 解析后的 JSON 字段与旧实现逐字段一致

### Requirement: swap 生命周期与失败降级

swap 目录 SHALL 随会话删除/归档/关闭清理并处理孤立目录；swap 写盘失败 SHALL 保留内存页并记录告警，不得丢失消息或破坏视图；并发写入与 `/message` 流式读取 SHALL 保持一致且无死锁。

#### Scenario: swap 写盘失败
- **WHEN** swap 目录不可写或写盘失败
- **THEN** 读取与后续消息操作仍正确，页保留在内存并告警

#### Scenario: 删除会话清理
- **WHEN** 删除或关闭会话
- **THEN** 对应 swap 目录与文件被清理
