## Why

`GET /session`（`session.list`）的查询参数在契约里是完整的 15 个（`core-wire` 的
`SessionListQuery`），但本仓实现只兑现了其中 10 个：`path`、`roots`、`includeWorktrees`、
`excludeCurrentSession`、`excludeTeam` 五个参数解析后被原样透传进 `ListSessionsParams` 再被丢弃，
调用方按契约传参得不到任何效果，且没有任何提示。同一接口还有三处类型口径与契约不一致，
合法请求会被当成参数非法拒绝：

1. `start` / `end` 契约是 JSON number（`f64`），实现按 `u64` 解析，小数直接 400。
2. `limit` 契约是 number，实现按 `usize` 解析，`10.5` 这类值 400。
3. `offset` 契约是 `i64`（`minimum: 0`），实现按 `usize` 解析，负数由反序列化报错，错误信封
   与显式判定的 400 不一致。

## What Changes

本仓（`session-management`，不在契约仓改任何类型）：

- 服务层 `Session::list_sessions` 兑现五个此前无效的参数：
  - `roots`：只列没有父会话的会话。
  - `path`：按目录前缀过滤（会话目录等于该路径或位于其下）。
  - `includeWorktrees`：目录过滤时把该目录所在仓库的主检出与关联工作树（linked worktree）一并
    算作匹配目录；只读 git 的 on-disk 布局，不调用 Git 服务、不执行 git 命令。
  - `excludeTeam`：剔除带团队归属的会话（`codeagent.team` 写入方登记过字段的会话）。
- HTTP 层 `GET /session`：
  - `excludeCurrentSession`：剔除 `ActiveSessionService` 记录的当前会话；为不破坏分页语义，
    请求服务时多取一条（`limit + 1`）再截断。
  - `start` / `end` / `limit` / `offset` 按契约的 number 形状接收并转换；越界或非法值统一返回
    `400 session.invalid_request`。
- 会话 ID 校验（`context-management-contracts`）：`validate_session_id` 不再要求 UUID 形状，
  只校验能不能直接当单段文件名（拒绝穿越、保留字符、Windows 保留名与超长名）。所有接收会话 ID
  的端点与存储入口共用这一份规则。

## Capabilities

### New Capabilities

- `session-list-filter`: `GET /session` 的筛选与分页参数全部生效，且参数类型口径与 `session.list`
  契约一致。

### Modified Capabilities

（无；既有 `directory`、`scope`、`workspace`、`search`、`includeArchived`、`withSubSession` 的
行为保持不变。）

## Impact

- 代码：`crates/core/plugins/context-management/session-management/src/codeagent/session/`
  （`queries.rs`、新增 `list_filter.rs`、`worktrees.rs`）、
  `.../src/plugin/codeagent/session_http.rs`。
- 测试：`tests/unit/codeagent/session/{list_filter,worktrees}/tests.rs`、
  `tests/integration/codeagent_session.rs`、`tests/plugin/http.rs`。
- 兼容性：五个参数此前无效果，现在有明确语义，属于**从无效到有效**的行为变更；缺省值一律不变，
  不传参数的请求结果与响应字段集合完全一致。
- 契约仓：不改。`ListSessionsParams` 五个字段已存在，本次只补实现。
- 数据：无格式变更。
