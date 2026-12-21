# 会话创建与查询的 gitBranch 修复设计

## 定位结论

真实 `codeagent.exe` 复现：

1. `POST /api/v2/session?directory=<git repo>` 与紧接着的 `GET` 没有 `gitBranch`，`metadata` 中没有 `git_branch`；
2. 首条消息前 `git_branch` 缺失，发消息后才出现。

根因有二：

- 懒落盘把 pending 判断拆在业务插件：`session-meta-cwd` / `session-meta-gitbranch` 创建时跳过写入，只靠 `message/created` 补写；其他显式元数据写入会把会话物化并清掉 `PendingInits`，被跳过的记账元数据永久丢失；
- `create_session` 响应没有派发 `post/session/get` waterfall。

## 决策

### D1 缓存归 transcript：会话先以内存模式运行

`PendingInits` 扩展为待落盘会话的内存 transcript 登记：

- `create_session` 只登记 init（工作目录、父会话、init 条目）与空缓冲，不触碰后端。
- 首条 user 消息前所有 `append_entry` 在会话初始化锁下按顺序进入内存缓冲；条目值在外层信封后补入 uuid，内存分配修订号（init 计划为修订 0，缓冲条目从 1 开始），生成 `AppendReceipt`；`expected_revision`、`operation_id` 幂等按内存修订校验。
- `read_events` / `read_events_stream` 对待落盘会话返回内存视图（init + 缓冲条目），支持 select / key_values / range / limit / direction 与快照跳过过滤；`get_transcript_path` 仍只回答计划路径，不建文件。
- `flush` / `cd` 迁移 / 删除保持不建文件；`relocate_transcript` 更新内存登记的落点目录；关闭/删除丢弃登记。

### D2 第一条 user 消息触发持久化

- `Transcript::append_entry` 识别 `TranscriptMessageInput::User`（即 user 角色条目）为切换点：
  1. 建转录（`create_selected`）；
  2. 写 init 条目；
  3. 按顺序把内存缓冲的全部条目写入后端，每成功一条从缓冲弹出（失败可从断点重试，`initialized` 标记防止重复写 init）；
  4. 写本次 user 消息并丢弃登记，返回后端回执；
  5. 之后写入直接路由到后端。
- 非 user 条目（cwd/gitbranch 元数据、模型/标题、附件/扩展等）继续进入内存缓冲，不提前落盘。
- 删除/关闭内存会话直接丢弃缓冲。

### D3 清理 session-meta 与业务插件的 pending 逻辑

- 移除上一版在 `session-meta` 核心/插件中的 `pending_meta` 缓存、`with_pending`、flush 钩子与 `PendingInits` 依赖，恢复普通写入管线；transcript 的内存视图与回执使 session-meta 的投影缓存/读取照常工作。
- `session-meta-cwd` / `session-meta-gitbranch` 不再依赖 `PendingInits`、不再跳过写入、不维护插件级分支缓存；统一通过 `SessionMetaService` 写入。
- `bootstrap-plan` 仅保留 `TranscriptService` 提供 `PendingInits` 与 `SessionService` 的依赖，`SessionMetaService` / cwd / gitbranch 不再声明 pending 依赖。

### D4 创建钩子与响应投影

- `CordisMetaEvents::create` 改用 `ctx.parallel` 等待 `session-meta/create` 订阅方完成，保证创建返回前内存 transcript 已写入初值元数据。
- `session-controller` 的 `POST /session` 与 `cd` 共用 `dispatch_info_get_waterfall`（定义在 `api/session.rs`），创建响应补齐 `gitBranch` 等字段。
- 语义确认：只改标题/模型但未发首条 user 消息的会话不落盘、不进入列表、重启不恢复；`GET /session/{id}` 在本进程内存可查。

## 验证

- transcript 集成：首条 user 消息前条目留在内存，`read_events` 返回内存视图；首条 user 消息按 init → 缓冲条目 → user 消息顺序落盘；后续直接落盘；pending 流式读取返回内存视图；路径/flush/迁移/删除不建文件。
- 业务插件：待落盘会话查询可读到分支、transcript 计划文件不存在；标题/元数据写入保持内存顺序，首条 user 消息后落盘。
- 更新既有 HTTP 插件测试：仅有标题/元数据没有 user 消息的会话不列入列表；写入首条 user 消息后再列出/可恢复。
- 真实 Core 黑盒与真实 `codeagent.exe` HTTP 复验 create/get/PATCH 返回 `gitBranch`、`metadata.git_branch`、`metadata.cwd`。
- `session-management` 全量单元/插件测试（除 3 项基线 malformed-id 外）、`session-controller` 插件测试通过。

## 文件结构

| 文件 | 变更 |
| --- | --- |
| `session-management/src/codeagent/transcript/pending.rs` | 待落盘会话内存缓冲、修订回执、断点状态 |
| `session-management/src/codeagent/transcript/transcript.rs` | 首条 user 消息触发物化、内存读写视图 |
| `session-management/src/codeagent/session_meta/session_meta/{mod.rs,write.rs}` | 移除上一版 pending 缓存，恢复普通管线 |
| `session-management/src/plugin/codeagent/session_meta.rs` | 移除 PendingInits 注入/flush 监听；保留 create 等待订阅方 |
| `session-management/src/plugin/codeagent/session_meta_{cwd,gitbranch}.rs` | 无 pending 依赖；统一写 session-meta |
| `session-controller/src/api/{session.rs,cd.rs}` | 共享 waterfall helper；创建响应补齐 |
| `bootstrap-plan/src/default_plan.rs` | 依赖清理 |
| 测试 | transcript 集成、plugin、HTTP 与真实 Core 黑盒 |
