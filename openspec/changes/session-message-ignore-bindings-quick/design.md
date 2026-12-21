# `session.messages` / `session.diff` 去掉目录与工作区归属校验设计

状态：删除新增的 `directory` / `workspace` 归属断言，参数保持契约兼容但不参与定位与校验。

## 决策

### D1 `session.messages` 接受并忽略 `directory` / `workspace`

`MessagesQuery` 继续反序列化 `directory` 与 `workspace`（契约 `SessionMessagesQuery` 的两个字段），
但不再调用 `get_cwd` / `get_workspace_id` 做归属比较：

- 删除 `reject_conflicting_bindings`、`validate_binding`、`canonical_path`。
- 两个字段只用于接受参数，不参与会话打开、消息读取、分页或过滤；相对路径、不匹配、同时给出都
  不再返回 400。
- `display_messages` 中为 pre-compact 展示读取会话目录的 `get_cwd` 保留，它不是请求参数校验。
- 其余参数校验（`limit`、游标、`role`、`skipGlobalScan`、`parentSessionId` 形状）保持不变。

### D2 其他位置排查结论

| 位置 | 现状 | 处理 |
| --- | --- | --- |
| `session_diff_http.rs` `DiffRoutes::target` | `directory`/`workspace` 互斥、`workspace` 匹配会话、`directory` 匹配会话 cwd，否则 400 | 删除这些断言；目标仍由会话自身绑定工作区与 cwd 决定 |
| `session_export` (`export.rs`) | `workspace` 不匹配会话记录的 `workspace_id` 时返回 NotFound | 属于导出内容的工作区范围语义，且不读取 cwd/路径，保留 |
| `session_http.rs` `GET /session` | `directory`/`workspace` 作为列表过滤条件传给 `list_sessions` | 过滤语义，不是归属断言，保留 |
| `session_statusline_http.rs` | `directory`/`workspace` 接受但不使用 | 已符合本次口径，保留 |
| `context_recap_http.rs` | 注释声明 `workspace` 为保留字段，仅按会话与 `directory` 覆写工作 | 无归属校验，保留 |

### D3 `session.diff` / `working-tree-diff` 清理方式

`DiffRoutes::target` 保留会话定位与工作区/工作树解析（`get_workspace`、`open_session` 兜底、
活动工作树根校验），仅移除对查询参数 `directory` / `workspace` 的断言。`SessionDiffQuery` /
`SessionWorkingTreeDiffQuery` 契约不变，新增/非法 `messageID` 校验保持不变。

## 文件结构

| 文件 | 改动 |
| --- | --- |
| `src/plugin/codeagent/session_http/messages.rs` | 移除归属断言函数与调用；`directory`/`workspace` 字段保留为接受但忽略 |
| `src/plugin/codeagent/session_diff_http.rs` | `target` 不再接收/校验 `directory`/`workspace`；调用方忽略查询中的这两项 |
| `tests/plugin/http.rs` | 消息归属测试改为断言不匹配/相对/互斥参数均返回 200 |
| `tests/integration/codeagent_file_backup_http.rs` | diff 非法查询测试去掉归属参数 400 断言 |
| `tests/codeagent_file_backup_http_blackbox.rs` | 真实 HTTP 黑盒补 diff / working-tree-diff 忽略归属参数用例 |
| `apps/server/tests/session_message_params.rs` | 黑盒归属断言改为忽略语义 |

## Test Design

| 用例 | 输入 | 期望 |
| --- | --- | --- |
| 消息忽略归属参数 | `directory=<不匹配>`、`directory=relative/path`、`workspace=<任意>`、`directory=...&workspace=...` | 均 200，消息响应与不带这两个参数一致 |
| diff 忽略归属参数 | `workspace=unknown`、`directory=relative`、`workspace=x&directory=y` | 返回正常差异结果而非 400 |
| 其他校验不回退 | 非法 `limit` / `role` / 游标、非法 diff `format` / 空 `messageID` | 仍返回 400 |

## 风险

- 原先依赖 400 识别目录不匹配的客户端会改为收到正常响应；会话 ID 本身仍是唯一定位依据。
- 移除 diff 断言后，请求传入的 `directory`/`workspace` 不再影响查询目标，目标固定为会话自身目录。
