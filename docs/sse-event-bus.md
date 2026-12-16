# SSE 事件总线详设

## 1. 目标与边界

公开事件先确认归属，再保存到独立文件 journal，订阅者按日志视图接收。SSE 不读取业务 SQLite，不推导业务 Namespace，也不聚合业务状态快照。独立事件分页、WebSocket、会话存储快照、检查点与备份保留各自协议。

| 层 | 职责 | 位置 |
| --- | --- | --- |
| 业务所有者与宿主作用域服务 | 真实 workspace、Session 代次与子 Scope | Session、Runtime、plugin-framework |
| 公开适配 | 明确公开类型、字段投影和已有绑定 | bootstrap 装配与 sdk-integration |
| 文件日志 | 持久确认、去重、保留和视图读取 | common/event-journal |
| HTTP / SSE | 参数、鉴权、游标、控制帧和连接治理 | bootstrap/events 与 sdk-integration |
| 客户端 | 应用确认、断线恢复、业务当前状态重读 | SDK 与实际消费方 |

## 2. 事件契约

业务帧为 {id,type,properties}；全局帧为 {workspace,payload}，workspace 键必填，进程事件为 null。事实 ID 为 journalIdentity:sequence；SSE id 是绑定日志身份及读取视图的不透明 cursor，两者不能互换。已登记的公开增量与普通事件同样写 journal。

控制帧包括 server.connected、server.heartbeat、server.checkpoint、server.stream_reset。connected 提供 journalId、workspace、scope、cursor；connected、heartbeat、stream_reset 没有 SSE id。checkpoint 的 id 是扫描游标，replayComplete 只表示追上建连时水位，不表示业务状态已对齐。

内部 Cordis 事件不自动公开，公开类型与可见性由组合根声明。每个 Workspace 有独立 Namespace；业务建立并持有自己的 Scope，公开请求向祖先传播到 Workspace 边界。全局 SSE 通过 journal 汇总，不通过一个跨 Namespace 的全局 Cordis 监听实现。

## 3. 发布、确认与顺序

```text
业务已有作用域与公开投影
→ 绑定接纳及归属校验
→ Workspace 边界接收公开请求
→ journal 追加并同步
→ 返回 EventAppendReceipt
→ 更新水位，唤醒相应视图
→ 实时和回放从相同日志读取
```

发布键及摘要用于重试去重；同键不同正文、队列满、退役或日志故障明确失败。普通通知 emit 不等同于持久确认。模型直接发布路径在持久确认失败时停止本次运行。

业务状态更新与 journal 没有跨业务原子事务。公开记录的可靠保存不代表发布之前的业务变化都已进入日志；各业务负责变化通知和自己的补偿策略。

## 4. 回放与恢复

/event 必须且只能提供 workspace 或兼容别名 directory；内部统一 workspace。/global/event 可选 workspace。Last-Event-ID 优先于 query cursor；无 cursor 从建连高水位开始，有 cursor 从校验后的日志位置续读。游标不能跨 workspace 或 instance/global 视图使用。

历史过期返回 409 event_history_expired；视图或日志身份不匹配返回 409 event_cursor_mismatch。读取过程中失效时发送 server.stream_reset 并结束连接。客户端区分原因：历史失效或日志换代需重建状态，视图错误和鉴权失败先纠正请求，暂时不可用退避重试。

### 不依赖 SSE 快照的状态对齐

1. 初次打开或需要重建状态时，为目标 workspace 建立新订阅，等待 server.connected。
2. 创建本轮对齐编号，读取当前关注的会话、消息和待处理事项；每项通过所属业务的只读接口获得。
3. 读取期间的通知标记对应资源需要刷新，用本地变更计数识别读取中发生的变化；同一资源合并为一个读取任务，必要时再次读取。
4. 用业务读取结果替换本地视图，拒绝迟到的旧轮结果。不要把旧 delta 直接追加到新状态；不能恢复的临时消息清除后重新展示。
5. 只有相关状态更新和事件处理成功后，才按连续顺序确认应用游标。超时、失败或缓存超限不能越过未完成位置。

该流程由客户端实现。SSE 不串调业务接口，也不触发会启动模型、工具或后台任务的 resume。缺失的状态读取能力由业务负责人补齐，不能改为总线查库。

在状态可读、通知最终到达、读取成功且变化可收敛时实现最终对齐。严格接续增量需要业务资源代次、revision、删除版本及必要的连续序号；cursor 不能替代业务版本。分页变化需要重读可见页，完整一致分页由业务提供。通知不能保证交付时，在重连、重新聚焦或显式刷新时补读。

## 5. HTTP 与路由

| 端点 | 用途 |
| --- | --- |
| GET /api/v1/event、GET /api/v2/event | 指定 workspace 的公开事件，兼容 directory 输入别名 |
| GET /api/v1/global/event、GET /api/v2/global/event | 全局或指定 workspace 的信封视图，要求 launcher 身份 |

SSE 状态快照接口已下线，旧路径返回 404。公开查询与响应类型、Schema、两版本 OpenAPI 及生成 SDK 入口同步移除。

/event 拒绝 workspace/directory 同传、session_id、未知参数及相对路径；路径词法规范化，不做 realpath 或目录预热。鉴权和凭证撤销仍由现有机制处理，Scope 不能代替权限检查。业务读取独立鉴权。

## 6. 执行、容量与生命周期

默认保留 24 小时、2 GiB、10 万条记录，按完整日志段清理；段目标 8 MiB、单条记录 2 MiB。公开发布队列和连接容量有界，满载明确失败。通知只唤醒，连接不复制整份历史。

持久化索引本身也是容量预算的一部分。新增或重构常驻索引时，先把每条记录的内存成本写成验收指标；字符串、路径和跨记录元数据放在所有者级表，不在每条记录里重复克隆；日志序号按连续前缀淘汰时使用紧凑顺序容器。合并前用同一份日志数据测量空目录与满目录的进程内存差值，并在变更说明中记录。2026-12 的 journal 索引实测从约 620 B/条降到约 190 B/条，功能行为由容量、游标、workspace 隔离和恢复回归覆盖。

重启恢复日志身份与提交位置，只修复未完成尾部，已提交内容损坏时拒绝继续服务。插件代次退役或停机停止接纳，排空已接纳写入并结束连接。设备撤权结束其连接。

状态对齐的并发、缓存、超时及重试由客户端和业务查询分别限制，SSE 不再提供快照容量配置。上述日志默认值不是性能压测承诺。

## 7. 消费者与观测

Rust SDK 的 SseProgress、EventFrame 支持按应用进度确认；顺序消费接口在继续读取时确认上一帧，并发恢复使用显式确认接口。网络收到不代表状态已应用。业务当前状态和恢复编排属于消费方，SDK 不自动拼装完整状态。

首次加载、游标失效和 stream_reset 的恢复方式见第 4 节。外部 UI、TUI、ACP 和独立网关需要各自迁移与验收，不能把本次 Core 接口删除视为这些项目已经升级。

观测连接、队列、拒绝与退役，不记录事件正文或凭据。journal 是可靠事件日志，诊断日志不能作为回放来源。早期 SQL/outbox 和快照屏障的交付记录仅供历史追溯，不构成当前协议。
