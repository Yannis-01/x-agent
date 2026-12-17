## Why

会话工作目录会随 `cd` 改变，`cd` 成功后把新目录写进 session-meta（事实是转录里的
`MetadataChanged` 条目，`plugin_name=session-meta-cwd`、`name=cwd`）。但关闭会话后再打开时，
恢复链路（`Session::open` → `restore` → `restored_context`）只从转录 init 条目取目录：

- `workspace.cwd`（当前工作目录）被赋成 init 记录的**创建时目录**，`get_cwd`、命令默认目录、
  按 cwd 解析的配置都回落到旧目录；
- `session_project_dir`（会话数据目录）也按创建目录推导，而 `cd` 已经把握手迁移到新目录；
- 查询层（`list_sessions` / `get_session` / `get_sub_session`）同样只读 init 条目的目录，
  客户端拿到的会话 `directory` 与磁盘事实不一致。

只在「打开会话时显式传入 cwd 覆写」时当前目录才正确，而 HTTP `/message` 触发的恢复传的是
`None`，进程重启后的客户端恢复也拿不到最后目录。`cd` 之后关闭再打开，工作目录回到创建目录，
这是既有测试注释里写明的已知边界，也是本次要修的对象。

## What Changes

- 恢复链路把转录里的 `MetadataChanged` cwd 事实作为“当前工作目录”的来源：`cd` 之后的最后目录
  在 reopen 后仍是当前目录。init 条目继续只表示“创建时目录”（`original_cwd` / `get_create_cwd`）。
- 恢复后的 `session_project_dir` 按磁盘事实（最后一次 cwd 事实）推导，不再回到创建目录；
  会话数据目录与 `cd` 迁移后的实际位置一致。
- 打开会话时的显式 cwd 覆写仍只改变当前目录（不改变创建目录、不改变数据目录）。
- 查询层（列表 / 详情 / 子会话）在未登记会话上把 session-meta 投影里的 `cwd` 作为当前目录，
  没有该字段时回退 init 目录；已登记会话继续使用注册表的当前目录。
- 跨项目恢复判定保持既有语义（比较创建目录），本次不改。
- 旧转录（没有 cwd 元数据事实）保持原行为：当前目录回退 init 记录；两者都没有时回退当前进程
  目录，与既有约定一致。

## Capabilities

### New Capabilities

- `session-cwd-restore`：会话重新打开（及查询）时的当前工作目录与数据目录，以转录里的 cwd 元数据
  事实为准。

### Modified Capabilities

无已发布的其他 openspec 条目。

## Impact

- 代码：`crates/core/plugins/context-management/session-management` 的
  `codeagent/session/{codec,lifecycle,queries}.rs`、`codeagent/session_meta_cwd`（常量复用）与
  `tests/{unit,integration,support}/**`。
- 契约：不改。`SessionApi` / `SessionMetaCwdApi` 签名、wire DTO、OpenAPI、HTTP 路由都不动。
- `bootstrap` 与其他插件：不改。
- 行为变化（需要联调确认）：
  - `cd` 后关闭再打开，`get_cwd` 与会话 `directory` 为最后目录；
  - 会话数据目录跟随最后目录；
  - 没有 cwd 元数据事实的旧转录行为不变。
