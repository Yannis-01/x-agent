# 子代理会话的精确打开设计（父会话即事实断言）

## 1. 结论先行

`open_session` 已经能打开子代理会话，但只有「按会话 ID 定位 + 全局扫描兜底」这一条路径。本次把它
补成两层：

```
open_session(id, cwd, Some(parent))  →  {parent 主转录所在项目目录}/{parent}/subagents/agent-{id}.jsonl
                                       （只认这一份；没有就是 NotFound）
open_session(id, cwd, None)          →  今天的行为：{project}/{id}.jsonl → projects/*/*/subagents/agent-{id}.jsonl
```

父子关系由落点直接给出，不需要读 init 再校验——与 `get_sub_session` 的结论一致。

## 2. 决策

### D1 `parent_session_id: Some` 是事实断言，不是提示

- 定位**只**在 `{父会话主转录所在项目目录}/{parent_session_id}/subagents/agent-{session_id}.jsonl`。
- 文件不存在 → 转录端口返回 `BackendUnavailable`，`read_history` 映射成 `SessionError::NotFound`。
- **不回落**全局扫描：调用方要的是「这条会话确实挂在这个父会话目录下」，扫到别的父目录里的同名文件
  反而会把问题掩盖掉（与 `locate_sub_session_for_read` 的既有取舍一致）。
- 路径就是证据：不去读 init 条目再校验父子关系（init 可能缺失或是旧数据）。

### D2 转录目标按参数二选一

`Session::read_history` 目前固定用 `TranscriptTarget::Session`。改为：

| 参数 | 目标 | 定位语义 |
| --- | --- | --- |
| `Some(parent)` | `TranscriptTarget::SubSession { session_id, parent_session_id }` | 父会话目录精确定位，不回退 |
| `None` | `TranscriptTarget::Session { session_id }` | 主文件 → 全局扫描（现状） |

`SubSession` 目标已在 `session-subagent-query` 变更里实现并有测试，这里只是复用，不改转录后端。

### D3 恢复出的父会话：init 记录优先，断言兜底

`SessionContext.parent_session_id` 现在的来源是 init 条目。断言给出时按「init 记录 → 断言」回退，
与查询侧 `Facts::from_init(init, metas, created, sub_session_parent)` 的口径一致：

- init 记录父会话 → 用它（老数据、正常数据都不变）；
- init 缺失或不含父会话（旧子代理转录没有 init 的边界）→ 用断言，句柄里能直接读到父子关系。

**不**用断言覆盖 init 记录的另一个值：两者不一致说明数据本身可疑，按 init 记录返回不会伪造事实。

### D4 已登记会话保持幂等

`open_session` 的第一条分支（已登记 → 直接返回句柄）不变：忽略 `cwd` 覆写，也忽略父会话断言。
理由与今天忽略 `cwd` 相同——会话已经在本进程可用，位置由注册表决定，不需要再证明。

### D5 线上入口：`GET /session/{sessionID}/message?parentSessionId=`

消息端点今天在会话未登记时先 `open_session` 再读视图。给它加可选 `parentSessionId`：

- 给出时按「该父会话目录下的子代理会话」精确打开；父会话对不上或文件不存在 → 404；
- 缺省时行为与今天完全一致；
- 形状沿用同组既有参数：线上 `parentSessionId`，Rust `parent_session_id`，可选。

## 3. 逐文件变更

### 契约仓（CodeAgentContracts）

| 文件 | 变更 |
| --- | --- |
| `context-management-contracts/src/session/session/api.rs` | `open_session` 增加 `parent_session_id: Option<&SessionId>` 与文档（断言语义、不回退、忽略已登记） |
| `core-wire/src/requests/session/mod.rs` | `SessionMessagesQuery` 增加可选 `parentSessionId` |
| `core-wire/tests/openapi_wire.rs` | 新参数的线上形状（可选、缺省不出现） |

### 本仓（CodeAgentCore）

| 文件 | 变更 |
| --- | --- |
| `codeagent/session/lifecycle.rs` | `open` / `read_history` 增参；`restored_context` 增加断言兜底 |
| `codeagent/session/session.rs` | `SessionApi::open_session` 转发 |
| `codeagent/session/fork.rs` | 调用点补 `None` |
| `codeagent/{compact,context,context_btw,session_meta_cwd}/…` | 调用点补 `None` |
| `plugin/codeagent/{session_http,context_http}.rs` | 消息端点解析 `parentSessionId` 并透传；其余调用点补 `None` |
| `tests/support/*`、`tests/codeagent_context.rs`、`tests/plugin/codeagent_session.rs`、`agent-coordination`/`agent-runtime`/`session-controller` 的测试假实现 | 签名适配（`None` 透传） |

## 4. 边界与失败语义

- 已登记会话：幂等返回句柄，不重发事件，不校验断言（D4）。
- 断言父会话不存在 / 目录下没有该文件 / 文件属于别人：`NotFound`（不区分，避免泄露落点）。
- 会话 ID 非 UUID 形状：转录端口在拼路径前拦住（`validate_session_id`），与今天一致。
- 父会话自身也是子代理会话（嵌套派发）：父会话目录恒为 `{project}/{parent_session_id}`，同样成立。
- 老数据（`{session_id}/subagents/agent-*.jsonl` 旧 fork 形态）：`None` 路径仍可读；`Some(parent)` 只认
  新形态，读到不就算不存在。

## 5. 测试策略

| 层 | 用例 |
| --- | --- |
| 单元 `lifecycle` | 断言命中、断言父不匹配 `NotFound`、`None` 走全局扫描（既有行为） |
| 集成 `codeagent_session` | `open_session(child, Some(parent))` 恢复出消息与 `parent_id`；`open_session(child, Some(other))` 为 `NotFound`；`open_session(child, None)` 仍可读 |
| 黑盒 `apps/server/tests` | 真实回环 HTTP + 真实 JSONL：`GET /session/{child}/message?parentSessionId={parent}` 200 且消息正确；父不匹配 404 |
| 契约 | `core-wire` 线上形状用例；`cargo check --workspace --all-targets --locked` |

## 6. 依赖与基线

- 契约侧是签名级破坏性变更，**必须与本仓 PR 同批合入**：本仓 `Cargo.toml` 把 CodeAgentContracts 依赖
  的 `rev` 钉到契约 PR 的提交，合入后 `cargo update` 一次即回到「跟随默认分支」。
- 本变更只依赖既有 `TranscriptTarget::SubSession` 与 `Layout` 的两级定位，不引入新的转录后端能力。
