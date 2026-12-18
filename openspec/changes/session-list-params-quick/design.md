# 会话列表参数落实与类型口径对齐

状态：`session.list`（`GET /session`）的 15 个查询参数在契约里齐备（`core-wire` 的
`SessionListQuery`），本仓 HTTP 层一个不落地解析并透传，但服务层只兑现 10 个：
`ListSessionsParams` 的 `path` / `roots` / `include_worktrees` / `exclude_current_session` /
`exclude_team` 被接受后丢弃（`queries.rs` 的 `list_sessions` 文档里写着「接受但无效（D11）」）。
同时三处类型口径与契约不一致，会让合法请求 400。本次把五个参数补成有效语义，并把类型收成契约
的形状；契约仓与本仓的 `ListSessionsParams` 类型都不动。

## 决策

### D1 只有服务层能决定列表内容，HTTP 层只做参数形状与当前会话

目录、时间窗、分页是服务层的事实；当前会话与 HTTP 参数类型是传输层的事实。因此：

- `roots` / `path` / `includeWorktrees` / `excludeTeam` 在 `Session::list_sessions` 内兑现，
  单元与集成测试都能直接在服务层验证。
- `excludeCurrentSession` 在 HTTP 层兑现：`ActiveSessionService` 由传输层持有，会话服务不持有
  活跃会话，把活跃会话塞进服务层要么改契约类型（本仓不能改 `ListSessionsParams`），要么把
  `Context` 传进业务层，两者都比在 HTTP 层剔除更差。

### D2 `roots` = 没有父会话

父会话的来源与 `parentID` 的投影同源：init 条目的 `parentSessionId`，子代理会话再叠加扫描给出的
父会话。`roots = true` 只保留两者都为空（`parentID` 缺省）的会话；`false` 与缺省不过滤。
派生（fork）出来的会话有 `parentID`，因此不算根会话——这与 `roots` 的「只给我主会话」用途一致。

### D3 `path` = 目录前缀，`directory` 仍是精确目录

两者分工不同，不能合并：`directory` 是「这个项目的会话」，`path` 是「这个目录及其子目录里的
会话」。判定用双方规范化后的组件前缀比较；规范化失败时比较原路径，与既有的 `same_directory`
口径一致。Windows 上盘符与路径段大小写不敏感（按组件做 ASCII 大小写折叠）。

### D4 `includeWorktrees` 只读 git 的 on-disk 布局，不引入 Git 服务

「该目录所在仓库的检出」= 主检出 + 全部 linked worktree。解析规则完全来自 git 的落盘格式，
只读文件系统：

- 从目录向上找 `.git`；是目录 → 主检出根为 `.git` 的父目录。
- 是文件 → 读首行 `gitdir: <path>`；路径形如 `<主检出>/.git/worktrees/<名>` 时说明当前目录是
  linked worktree，主检出由该路径反推；路径不在 `worktrees/` 下（子模块 `modules/` 等）→ 视为
  不是工作树，放弃展开。
- worktree 名单：`<公共 git 目录>/worktrees/<名>/gitdir` 的内容是 `<工作树>/.git`，取其父目录。

不做 Git 服务依赖的理由：会话插件属于 context-management，工作树判定是纯事实读取；引入
`GitService` 需要把服务句柄传进业务层，且 Git 插件不在时必须降级。代价是绑定 git 的落盘布局
（近十年稳定），因此把解析集中在一个模块里，未来换实现只动这一处。

非 git 仓库、读不到 `.git`、子模块三种情况都返回空列表：`includeWorktrees = true` 退化为只匹配
`directory` 本身，与 `false` 等价，不报错（不因为环境不是 git 就 400）。

### D5 `excludeTeam` = 有 `codeagent.team` 写入方字段的会话

团队成员的归属指针写在 session-meta 的 `("codeagent.team", "membership")`（agent-team 插件的
`POINTER_PLUGIN` / `POINTER_NAME`）。会话插件按**写入方前缀**判定：任何 `codeagent.team` 或
`codeagent.team.*` 写入的字段都算团队归属，这样团队成员的信箱游标等字段同样命中，也不依赖字段
名。判定只读元数据，不向 agent-team 发请求；跨插件读同一个 meta 是既有的只读约定（`tag`、`cwd`
同理）。

### D6 `excludeCurrentSession` 在 HTTP 层剔除，并保持分页语义

剔除发生在分页之后会让当页少一行、调用方按 `limit` 判断「还有下一页」时提前收尾。因此请求服务层
时把 `limit` 加一，剔除当前会话后再截断到调用方的 `limit`：页大小、偏移、顺序都不变，只可能有
一行被剔除。`limit` 缺省（全量）时不需要加一。

### D7 三处类型口径按契约收口

| 参数 | 契约 | 传输层接收 | 转换 |
| --- | --- | --- | --- |
| `start` / `end` | number（epoch 毫秒） | `Option<f64>` | 向下取整成 `u64`；负数、非有限值 400 |
| `limit` | number | `Option<f64>` | 向下取整成 `usize`；负数、非有限值 400；超出 `usize` 上限 400 |
| `offset` | i64，`minimum: 0` | `Option<i64>` | 负数 400；其余转 `usize` |

非法值一律 `400 session.invalid_request`，文案固定说明是哪个参数，不转发 serde 原文（原文带字段
路径与本机类型名）。服务层继续用 `u64` / `usize`：契约语义就是整数毫秒与条数，只有传输层要容忍
number 的小数写法。

### D8 未知查询参数仍然宽松忽略

契约的 `SessionListQuery` 带 `deny_unknown_fields`，传输层的 `ListQuery` 没有。补齐严格性需要拆掉
`flatten`（serde 的 `flatten` 与 `deny_unknown_fields` 不兼容），等于重写参数解析，收益只是「多传
参数从静默变 400」。本次明确不做，记录为已知宽松点。

### D9 会话 ID 不再校验 UUID 形状，只校验能不能当文件名

`validate_session_id`（`context-management-contracts`）原先只接受 8-4-4-4-12 十六进制形状。它被
HTTP 端点、转录存储、媒体路径、导出、分叉与归档共用，于是任何一个**合法文件名但不是 UUID** 的 ID
都会被当成 400。会话 ID 的实质约束只有一条：它要能拼进 `{project_dir}/{session_id}.v2.jsonl` 与
`{project_dir}/{session_id}/`。因此校验改为「单段文件名的跨平台交集」，形状完全不看：

- 拒绝空串、`.`、`..`，以及结尾是空格或点的写法；
- 拒绝路径分隔符 `/`、`\`、控制字符与 NUL，以及 Windows 保留字符 `< > : " | ? *`；
- 拒绝 Windows 保留设备名（`CON`/`PRN`/`AUX`/`NUL`/`COM1`–`COM9`/`LPT1`–`LPT9`，带扩展名同样拒绝）；
- 拒绝超过 246 字节（255 字节文件名上限减去 `.v2.jsonl` 的 9 字节）。

判定按 Windows 口径取交集：同一条规则在 POSIX 上同样安全，跨平台行为一致。UUID 仍是默认生成形态
（`ids.rs` 用随机源生成），只是不再是唯一合法形状。`validate_agent_id`（子代理侧链文件名）不在本次
范围内，保持「非空且 `[0-9a-fA-F-]`」。

## 文件结构

| 文件 | 改动 |
| --- | --- |
| `src/codeagent/session/queries.rs` | `list_sessions` 改为「收集 → 过滤 → 排序 → 分页」；`Listed` 增加父会话与团队标记；`session_metas` 返回元数据 + 团队标记；`same_directory` / `canonical_or_self` 移到过滤模块 |
| `src/codeagent/session/list_filter.rs`（新） | `ListFilter::resolve(ListSessionsParams)` + `matches(&Listed)`；目录/前缀/根会话/工作树/团队/归档/时间窗/工作区/搜索全部条件集中在这里 |
| `src/codeagent/session/worktrees.rs`（新） | `linked_worktrees(目录) -> Vec<PathBuf>`：git on-disk 布局解析 |
| `src/plugin/codeagent/session_http.rs` | `ListQuery` 的类型与转换、`excludeCurrentSession` 剔除、多取一条 |
| `tests/unit/codeagent/session/{list_filter,worktrees}/tests.rs`（新） | 前缀判定、工作树解析（主检出 / linked / 子模块 / 非仓库） |
| `tests/integration/codeagent_session.rs` | 服务层五个参数的正反例（含真实临时目录的工作树） |
| `tests/plugin/http.rs` | 类型口径（小数、负数、越界）、`excludeCurrentSession` 分页 |
| `context-management-contracts/src/validation.rs` | `validate_session_id` 改为文件名安全性校验，新增 `SESSION_ID_MAX_BYTES` |
| `context-management-contracts/tests/unit/validation/tests.rs`（新） | 任意文件名形状接受、穿越/保留字符/保留名/超长拒绝 |
| `session-management/tests/**` | 原先依赖「非 UUID 即 400」的用例改用「不能当文件名的 ID」 |

## Test Design

| 用例 | 输入 | 期望 |
| --- | --- | --- |
| 根会话过滤 | 一个主会话 + 一个有父会话的会话，`roots=true` | 只返回主会话 |
| 路径前缀 | 会话目录 `/proj` 与 `/proj/sub`，`path=/proj` | 两条都返回；`path=/proj/sub` 只返回后者 |
| 工作树展开 | 真实临时目录：主检出 + linked worktree，其中各有会话，`directory=主检出`、`includeWorktrees=true` | 两条都返回；`false` 时只返回主检出的那条 |
| 非仓库降级 | 普通目录，`includeWorktrees=true` | 与 `false` 相同，不报错 |
| 团队剔除 | 一个会话写入 `("codeagent.team","membership")`，`excludeTeam=true` | 该会话不出现；`false` 时出现 |
| 当前会话剔除 | 两个会话，激活其中一个，`excludeCurrentSession=true&limit=1` | 返回另一个，且条数为 1（不是 0） |
| 类型口径 | `start=1.5`、`limit=10.5`、`offset=-1`、`limit=abc` | 前两个 200 并按整数处理；后两个 400 `session.invalid_request` |

## 风险

- `path` / `roots` / `includeWorktrees` / `excludeTeam` 的语义在契约仓只有参数名、没有说明文档。
  本次的语义按参数名与 Core 领域模型推定并写进 spec；若上游客户端的期望不同（例如 `roots` 还
  包含 fork），改动面集中在一个过滤模块与 spec，不需要动传输层。
- 工作树解析绑定 git 落盘布局；布局异常时一律降级为不展开，不产生错误响应。
