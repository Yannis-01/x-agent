# `session.messages` 查询参数落实设计

状态：`session.messages` 契约的 `SessionMessagesQuery` 有 10 个查询参数，当前 HTTP 处理只解析
`parentSessionId`，其余 9 个被忽略。本次在 `session-management` 的 HTTP 适配层补齐语义并保持
默认行为不变；契约仓与响应结构不动。

## 决策

### D1 参数解析在传输层，统一 400 `session.invalid_request`

`MessagesQuery` 按契约接收全部 10 个参数：

| 参数 | Rust 字段 | 类型 | 口径 |
| --- | --- | --- | --- |
| `directory` | `directory` | `Option<String>` | 归属断言，绝对路径 |
| `workspace` | `workspace` | `Option<String>` | 归属断言，工作区标识 |
| `limit` | `limit` | `Option<i64>` | 契约整数，`>= 0` 且不超过契约上限 `9007199254740991` |
| `before` / `after` / `around` | 同名 | `Option<String>` | 消息 ID 游标，三者互斥 |
| `role` | `role` | `Option<String>` | 仅 `user` / `all` |
| `skipGlobalScan` | `skip_global_scan` | `Option<bool>` | 布尔开关 |
| `expandSubagent` | `expand_subagent` | `Option<bool>` | 布尔开关 |
| `parentSessionId` | `parent_session_id` | `Option<String>` | 既有父会话断言 |

数值/枚举/布尔形状非法由 serde 提取器拒绝（400，路由派生的 `session.invalid_request`）；负
`limit`、超上限、非法 `role`、互斥参数与未知游标由处理函数返回显式 400。错误正文不回显本机路径或
serde 原文。

### D2 `directory` / `workspace` 是归属断言，不参与定位

与 `session.diff` 同一口径：

- `directory` 与 `workspace` 互斥；同时出现 400。
- `workspace` 必须非空白且等于 `get_workspace_id(session_id)`；`None` 视为不匹配。
- `directory` 必须绝对路径，且等于 `get_cwd(session_id)` 或其规范路径；相对路径或不匹配 400。

查询目录不传给 `open_session`，不能把请求重定向到另一会话或任意本机目录。断言在目标会话已定位
（必要时恢复）之后、返回消息之前执行；会话不存在仍是 404。

### D3 游标分页语义

分页作用在「最终要返回的消息列表」上（已做 mute 过滤、消息合并、角色过滤与子代理展开）。
游标值就是线上 `info.id`，`cursor.previous` = 当前结果集首条消息 ID（之前还有消息时），
`cursor.next` = 当前结果集末条消息 ID（之后还有消息时），否则两端为 `null`：

- 无游标：给出 `limit` 时取列表末尾最新的一页（`limit` 条）；不给出 `limit` 时返回全量。
- `before=<id>`：取该消息之前（开区间）的最近 `limit` 条；`limit` 缺省取之前全部。
- `after=<id>`：取该消息之后（开区间）的最近 `limit` 条；`limit` 缺省取之后全部。
- `around=<id>`：以该消息为锚点取最多 `limit` 条（包含锚点），尽量在锚点两侧居中，靠边时向另一侧
  补齐；`limit` 缺省返回全量。
- `before` / `after` / `around` 同时出现多于一个：400。
- 游标 ID 不在当前过滤后的消息列表里：400。
- `limit=0`：返回空列表，游标两端 `null`。

游标按「当前列表前/后是否还有元素」计算，因此把返回的 `previous` 传给 `before`、把 `next` 传给
`after` 时只要游标非 null 就必定能得到非空数据，满足契约对游标的说明。

### D4 `role` 过滤投影后的角色

`role=user` 只保留投影后 `info.role == "user"` 的消息（含工具结果、附件、扩展消息，它们按既有
投影规则都是 user 角色）；`role=all` 或缺省不过滤。过滤发生在分页之前，游标在过滤后的列表中解析。

### D5 `skipGlobalScan` 禁止未登记会话的全局恢复

默认 `false` 行为不变：会话不在注册表时经 `open_session` 从磁盘恢复（允许全局扫描兜底）。
`true` 时：

- 会话已在注册表：照常返回消息。
- 未登记且给出 `parentSessionId`：按父会话目录精确打开子代理会话，不回落全局扫描。
- 未登记且没有 `parentSessionId`：直接 404，不触发全局转录扫描。

### D6 `expandSubagent` 合并下级子代理会话消息

`expandSubagent=true` 时，先经 `TranscriptApi::list_sub_transcripts(None)` 取全部子代理会话与
父会话关系，从目标会话出发按层遍历得到全部下级会话（含嵌套），逐个读取消息视图并套用同样的
display/pre-compact 展示规则；每个会话内部独立做消息合并、工具结果合并与父消息归属，避免把子代理
的助手消息挂到父会话的用户消息上。合并后的列表按 `info.time.created` 稳定排序（缺失/相同时间戳
保持父会话在前、子代理按遍历顺序追加）。`info.sessionID` 保留每条消息自己的会话标识，客户端可据此
区分。分页、角色过滤与游标在合并后的列表上统一执行。

子代理会话未登记时先按父会话断言打开；嵌套子代理的父转录可能不在主文件布局上，精确打开失败时
回退按会话 ID 打开。展开只读，不创建会话消息、不修改既有会话内容（未登记会话按既有 `open_session`
路径登记）。

### D7 代码组织

消息处理从 `plugin/codeagent/session_http.rs` 拆入 `plugin/codeagent/session_http/messages.rs`
（`#[path = "session_http/messages.rs"] mod messages;`），主文件保留路由注册、列表、查询、删除、
激活与共享错误辅助；分页、过滤、展开、投影渲染集中在消息模块，单文件与单函数保持精简。

## 文件结构

| 文件 | 改动 |
| --- | --- |
| `src/plugin/codeagent/session_http.rs` | 路由注册改为引用 `messages::MessagesQuery` 与 `messages::messages`；移除消息投影实现；保留共享 `invalid_request` |
| `src/plugin/codeagent/session_http/messages.rs`（新） | `MessagesQuery`、会话加载与 `skipGlobalScan`、目录/工作区断言、子代理展开、角色过滤、游标分页、既有 `message_with_parts` / 合并 / 工具结果 / 展示读取逻辑 |
| `tests/plugin/http.rs` | 参数形状、归属断言、角色过滤、分页游标、互斥/未知游标、skipGlobalScan 与 expandSubagent 用例 |
| `tests/plugin/codeagent_session.rs` | 测试挂载辅助返回内存转录后端句柄，供布置子代理父子关系 |
| `apps/server/tests/session_message_params.rs`（新） | 真实 `LocalService` + TCP HTTP + JSONL：消息参数、父子会话展开与重启后 `skipGlobalScan` 黑盒 |

## Test Design

| 用例 | 输入 | 期望 |
| --- | --- | --- |
| 角色过滤 | 用户/助手交替消息，`role=user` | 只返回 role=user 的消息；`role=all` 返回全部 |
| 尾页与 before | 6 条消息，`limit=2`；再用返回的 `cursor.previous` 请求 `before` | 首屏为最后 2 条且 `next=null`、`previous` 非空；上一页为前一条窗口，拼接无重叠 |
| after | `after=<mid>&limit=2` | 返回该消息之后 2 条且 `previous` 非空 |
| around | `around=<mid>&limit=3` | 包含锚点且总数 3，两侧尽量均衡 |
| 游标互斥与未知游标 | `before=a&after=b`；`before=ghost` | 均 400 `session.invalid_request` |
| limit 非法 | `limit=-1`、`limit=9007199254740992`、`limit=abc` | 均 400 |
| 归属断言 | `directory=<cwd>` / `workspace=<id>` 正例；不匹配、相对目录、两者同时给出 | 正例 200；反例 400 |
| skipGlobalScan | 关闭并重启后不登记会话，`skipGlobalScan=true` 无父断言 vs `false` | `true` 404；`false` 200 恢复 |
| 子代理展开 | 父会话与子代理会话各有消息，`expandSubagent=true/false` | `true` 同时包含两条且 `sessionID` 各自正确；`false` 只含父会话消息 |

## 风险

- `before`/`after`/`around`/`skipGlobalScan`/`expandSubagent` 的语义在契约仓只有参数名，没有说明
  文档。本次按参数名、游标文档与 Core 领域模型推定并写进 spec；若上游期望不同（例如无游标 `limit`
  取最早一页而非最新一页），改动集中在消息模块的分页函数。
- `expandSubagent` 通过 `list_sub_transcripts` 全项目扫描枚举子代理，仅在显式开启时发生；大项目
  下成本高于普通查询。
- 子代理会话 `open_session` 在展开路径上可能登记未登记会话，与现有消息端点恢复未登记会话的行为
  一致。
