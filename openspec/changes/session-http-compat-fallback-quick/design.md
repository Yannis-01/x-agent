# 会话 HTTP 兼容回退设计

## 决策

### D1 `session.list` 的 `limit` 负数按未传处理

`SessionListQuery.limit` 是可选 `f64`，契约未声明最小值。解析规则：

- `None`、非有限值、负数：视为未传，不限制条数；
- 有限非负数：向下取整，超过 `usize::MAX` 时夹到 `usize::MAX`（效果等同全部返回）；
- `0`：仍返回空数组；
- `offset`、`start`、`end` 保留既有严格校验（负数 400）。

### D2 `session.context` 不存在会话返回默认上下文且不物化

处理顺序：

1. 校验会话 ID 形状（非法仍 400）；
2. 经 `SessionService::session_exists` 查询存在性；查询失败映射为既有错误信封；
3. 不存在：直接返回 200 JSON：
   `{session_id, token_budget: {used: 0, available: 0, percentage: 0},
   summary: "Session not active", attachments: []}`，其他字段缺省；
   不调用 `open_session`/`create_session_context`，也不派发 waterfall；
4. 存在：沿用 `ensure_context_open`、`analyze_context`、转录摘要/附件与
   `post/context/query` waterfall。

### D3 `session.diff` 与 `working-tree-diff` 不存在会话回退目录

`DiffRoutes::target` 先查会话存在性：

- 存在：沿用会话自身绑定工作区与 cwd、活动工作树根校验，忽略查询参数中的
  `directory`/`workspace`（保持既有行为）；
- 不存在：不创建或打开会话，目标取查询参数 `directory`（空白视为缺省）；
  相对路径按进程当前目录解析；缺省取进程当前目录；不设置活动工作树根。
- `diff` 的 `messageID`、`format` 校验与 `working-tree-diff` 的目标解析共用该回退。

## 文件结构

| 文件 | 改动 |
| --- | --- |
| `src/plugin/codeagent/session_http.rs` | `limit` 解析负数/非有限值为未限制 |
| `src/plugin/codeagent/context_http.rs` | 未知会话提前返回默认上下文，不创建上下文 |
| `src/plugin/codeagent/session_diff_http.rs` | 未知会话按 directory/当前目录回退目标 |
| `tests/plugin/http.rs` | 更新列表负数 `limit` 用例并断言返回全部 |
| `tests/integration/codeagent_file_backup_http.rs` | 未知会话 diff 断言 200 |
| `tests/codeagent_context/query.rs` | 未知会话 context 默认响应与无副作用断言 |
| `tests/codeagent_file_backup_http_blackbox.rs` | 真实 HTTP 覆盖未知会话 diff 回退 |

## Test Design

| 用例 | 输入 | 期望 |
| --- | --- | --- |
| 负数 limit 无限制 | 3 个会话，`scope=all&limit=-1` / `limit=-2.5` | 200，与 `limit=999999` 结果一致且至少 3 条 |
| 其他负数参数 | `offset=-1`、`start=-1`、`end=-0.5` | 400 `session.invalid_request` |
| 未知会话 context | `GET /session/non-existent-session-id-12345/context` | 200 默认四要素，会话仍不存在 |
| 未知会话 diff | `GET /session/non-existent-session-id-12345/diff?directory=...` | 200 JSON 数组，不报 404/400 |
| 既有会话 diff 忽略归属参数 | `directory=relative`、`workspace=x` | 响应与缺省一致 |

## 风险

- `limit` 负数从 400 改为返回全部；客户端若依赖 400 需调整。
- 未知会话 diff 回退到调用方指定的目录；接口仍受既有认证范围保护，
  且不会读取/创建会话数据。
