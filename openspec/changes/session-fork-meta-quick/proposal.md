## Why

`fork_session` 对订阅方而言是一次「新建」：它已经补发 `session/created`，但有三处缺口：

1. **分叉标记不显式**：`created` 的附带参数里只有 `forkMode` / `parentSessionId` / `parentType` /
   `agentId` 四个键，没有一处直接说明「这是分叉」；订阅方要知道「有 `forkMode` 就是分叉」这条隐含
   规则，键名也散落在 `fork.rs` 一处字符串里。
2. **分叉出来的会话丢元数据**：元数据的事实源是转录里的 `MetadataChanged`，而 clone 的默认形态
   （`full=false`，HTTP 分叉与继承型子代理都走它）只从最后一个压缩边界开始复制——边界之前的
   标题、标签、选模、权限模式、worktree 绑定等事实**全部不进入新会话**；按锚点截断时锚点之后的
   事实同样丢失；branch 形态自己只有一行基线指针，父会话被删除后基线连同元数据一起消失。
   `session-meta` 收到 `created` 时只补空投影并跑初值 hook，不感知分叉、也不补这些缺口。
3. **分叉请求里的自定义标题没有进入 `created`**：公共 `session.created` 通知对分叉会话一律报
   默认标题 `(session)`。

## What Changes

- 新增 `codeagent::session::fork_origin`：把分叉会话 `created` 参数的键名收成一处常量，并提供
  `ForkOrigin`（来源会话、内容形态、父类型、子代理标识）与它的双向转换。`fork_session` 发布
  `created` 时附带显式标记 `isFork: true`，其余四个键保持不变；给出 `custom_title` 时同时附带
  `title`，不落盘分叉同时附带 `disablePersistence: true`（与创建请求的同名字段一致）。
- `session-meta` 的 `on_session_created` 感知分叉：先从来源会话的当前快照**补齐目标会话缺失的键**
  （目标已有的键一律保留），每个键走普通提交链路（pre hook → `MetadataChanged` 事实 → post →
  `session/updated`），然后再发布 `session-meta/create` 让初值 hook 照常运行。
- 不改变：`created` 的发布时机与顺序（登记 / 恢复之后、`state-restored` 之后）、转录层的 clone /
  branch 复制语义、不落盘分叉不写任何转录的约定。

## Capabilities

### New Capabilities

- `session-fork-meta`: 分叉会话的 `created` 事件显式标记分叉，并由 session-meta 继承来源会话的元数据。

### Modified Capabilities

（无。）

## Impact

- 本仓 `crates/core/plugins/context-management/session-management/`：
  `src/codeagent/session/{fork_origin.rs, fork.rs, mod.rs}`、
  `src/codeagent/session_meta/session_meta/mod.rs`；测试 `tests/integration/codeagent_session_fork.rs`、
  `tests/integration/codeagent_session_meta_fork.rs`、`tests/unit/codeagent/session/fork_origin/tests.rs`。
- 契约：不改契约仓，也不改仓内 `crates/core/contracts/`。`SessionCreatedPayload.params` 本就是
  「原样转交、订阅方按需取用」的参数袋，分叉标记放在这里与既有四个键同构；若后续要升级成
  `SessionCreatedPayload` 的类型化字段，`ForkOrigin` 就是现成的迁移边界。
- 兼容性：既有订阅方读 `forkMode` 等四个键的行为不变；只有订阅 `session-meta/create` 并假定
  「分叉会话没有元数据」的订阅方会看到继承值——这类假定本身与 `full=true` 的既有行为矛盾。
- 不落盘分叉（`disable_persistence`）没有转录，因此没有元数据事实：这是既有约定（`session-meta-cwd`
  对它同样跳过写入），本次不改，见 design 的分析。
