## Why

`create_session` 与 `get_session` 在会话还没有首条用户消息时不返回 `gitBranch`，`metadata` 里也没有 `git_branch`。

根因是懒落盘把「会话是否物化」拆散到了业务插件：`session-meta-cwd` / `session-meta-gitbranch` 创建时因待落盘跳过写入，只等 `message/created` 补写；而其他元数据写入（初始模型、权限模式、标题）会先物化转录并清掉 `PendingInits`，被跳过的 `cwd` / `git_branch` 就永久丢失。缓存不应由各业务插件或 session-meta 单独维护，应该是 transcript 自身的职责。

## What Changes

- 把懒落盘改为 transcript 内存模式：
  - `create_session` 只登记 init 与工作目录，会话以内存 transcript 运行；第一条 user 消息前所有 `append_entry`（元数据、附件等）都按修订顺序缓存在内存，`read_events` / 流式读取返回内存视图，不写磁盘、不建会话文件；
  - 第一条 user 消息（`TranscriptMessageInput::User`）写入时，把 init、缓存条目与本次消息按顺序落盘并切换为持久化；失败保留断点可重试；关闭/删除丢弃内存登记；
  - `cd` 在内存模式只更新待落盘目录。
- 去掉上一版引入的 `session-meta` pending 缓存与 `PendingInits` 依赖；`session-meta-cwd` / `session-meta-gitbranch` 不判断 pending、不跳过、不维护分支缓存，统一正常经 `SessionMetaService` 写入 transcript。
- `session-meta` 的创建钩子等待所有 `session-meta/create` 订阅方完成，确保创建响应前元数据已写入内存 transcript。
- `session-controller` 的创建会话响应派发共享的 `post/session/get` waterfall，与 GET / `cd` 共用字段投影链路。

## Capabilities

### New Capabilities

- `session-gitbranch-lifecycle`: 创建与查询在首条 user 消息前也返回当前分支信息；首条 user 消息前 transcript 运行在内存侧，首条 user 消息触发持久化。

## Impact

- 代码：`session-management` 的 `transcript` 核心（`pending.rs` / `transcript.rs`）、移除 `session_meta` 的 pending 缓存、`session-controller` 的 `api/session.rs` 与 `api/cd.rs`（共享 waterfall helper）、`bootstrap-plan` 依赖清理。
- 行为变化：创建后只改标题/选模型但未发首条 user 消息的会话不落盘，不进入基于磁盘扫描的会话列表，重启后不恢复；`GET /session/{id}` 在本进程内存可查。
- 测试：`session-management` transcript 集成测试覆盖内存视图与首条 user 消息按序物化；plugin 测试覆盖待落盘查询与元数据顺序；真实 Core 黑盒覆盖 create/get/PATCH 首条消息前返回 `gitBranch` 与 `metadata.git_branch`。
