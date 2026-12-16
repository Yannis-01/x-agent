# 分叉会话的 created 标记与元数据继承设计

## 1. 结论先行

分叉出来的会话对订阅方是一次新建，所以 `fork_session` 继续在登记之后补发 `session/created`（现状，
有测试钉住）。本次在这条事件上补两件事：

```
fork_session(source, options)
  ├─ 转录层 fork（clone / branch / 子代理落点） → 登记（open_session 或 register_in_memory）
  ├─ session/state-restored                                   ← 现状
  ├─ session/created { session_id, cwd, params: {
  │     isFork: true,                 ← 新增：显式标记
  │     parentSessionId, forkMode, parentType, agentId?,   ← 现状键，不变
  │     title?                        ← 新增：给出 custom_title 时附带
  │  } }
  │     └─ session-meta.on_session_created
  │          ├─ ForkOrigin::from_create_params → 从来源会话补齐目标缺失的键   ← 新增
  │          └─ session-meta/create（cwd / git 分支 / 标题 / 选模的初值 hook）  ← 现状
  └─ register_custom_title（非插件宿主的直接登记，与 title 参数同值）        ← 现状
```

## 2. 决策

### D1 分叉标记放在 `created` 的参数袋里，并由一个类型收口

- `SessionCreatedPayload` 定义在契约仓，本次不改契约；`params` 本就是「创建请求原样转交、订阅方按需
  取用」的参数袋，`forkMode` 等四个键已经在里面。
- 新增 `codeagent::session::fork_origin`：常量 `FORK_FLAG = "isFork"`、`FORK_SOURCE =
  "parentSessionId"`、`FORK_MODE = "forkMode"`、`FORK_PARENT_TYPE = "parentType"`、`FORK_AGENT_ID
  = "agentId"`、`FORK_TITLE = "title"`；`ForkOrigin { source_session_id, mode, agent_id,
  parent_type }`；`into_create_params()` 与 `from_create_params()` 互为逆运算。
- `isFork: true` 是**唯一**的判定依据：订阅方（本次是 session-meta）用 `ForkOrigin::from_create_params`
  判定，不再各自拼字符串。`forkMode` 缺失或无法识别时按 `Clone` 处理：内容形态只影响转录怎么复制，
  不影响「这是分叉」的结论。
- `title` 只在 `ForkOptions.custom_title` 非空时附带。标题插件在 `session-meta/create` 里按 `title`
  写用户命名（与普通创建同一条路径），公共 `session.created` 的投影也据此给出标题；
  `register_custom_title` 保留给没有标题插件的宿主，两者写同一个值。
- `disablePersistence` 只在不落盘分叉时附带，键名与创建请求的同名字段一致：它不是分叉事实，而是
  新会话的属性，订阅方（本次是 session-meta）据此知道这个会话没有转录。这两项都由
  `ForkRequestParams` 转交，与 `ForkOrigin`（来源事实）分开表达。

### D2 session-meta 只补目标缺失的键

`on_session_created` 读到分叉标记时，在发布 `session-meta/create` 之前：

1. 读来源会话的当前快照（`snapshot(source)`：活跃会话命中缓存，未打开的会话从转录重建）。
2. 读目标会话的当前快照；对**来源有、目标没有**的每个键，按普通写入 `set()` 到目标会话。

规则与理由：

- **只补缺失、不覆盖已有**。目标已有的键有三种来源，都必须保留：转录复制带来的事实（`full=true`
  或压缩边界之后的部分）、分叉请求给出的自定义标题（`title` 参数 / `register_custom_title`）、更早
  到达的初值 hook 写入。因此继承对已有值幂等，重复收到 `created` 不会改写任何东西。
- **每个键走普通提交链路**：pre hook 可以拦截（`Rejected` 只跳过该键），事实以 `MetadataChanged`
  追加到目标会话自己的转录，post hook 与 `session/updated` 照常发布——继承值与手写值同构，重启后
  由转录重建，不依赖来源会话继续存在。
- **元数据是会话级状态，跟随来源的当前值**：按锚点截断的分叉，其对话历史停在锚点，但标题、标签、
  选模、权限模式、worktree 绑定这些不是对话的一部分，缺失时按来源会话**现在**的值补齐。
- **来源读不到不阻塞创建**：`snapshot(source)` 失败只记 warn，照常发布 `session-meta/create`。
- **不落盘分叉直接跳过**：`created` 带 `disablePersistence: true`（`ForkRequestParams` 转交）的会话没有
  转录，也就没有元数据事实，继承在读来源之前就返回，只记一条 debug。这类会话本来就没有元数据
  （见 §3.4）。
- **目标写入失败立即停止**：落盘会话上的 `Persist` / `NotActive` / `Stale` 都意味着继续逐键尝试只会
  得到同样的结果，首个失败即停止并记一条 warn；`Rejected` 是 pre hook 对单个键的策略结论，只跳过
  该键。两种情况都不阻塞随后的 `session-meta/create`。

### D3 事件顺序不变

`state-restored` → `created` → `register_custom_title` 保持现状。继承发生在 `created` 的订阅方内部、
`session-meta/create` 之前，因此初值 hook 看到的目标会话已经带上继承值：cwd / git 分支 hook 会用
相同值再写一次（幂等）；`title` / `model` 参数存在时覆盖继承值——分叉请求显式给出的值优先。

## 3. fork 场景的数据丢失分析

元数据的事实源是转录里的 `MetadataChanged`。分叉是否丢元数据，取决于新会话的转录里有没有这些事实。

| # | 场景 | 现状 | 结论 |
| --- | --- | --- | --- |
| 3.1 | clone，`full=false`（HTTP 分叉缺省、继承型子代理） | 只从最后一个压缩边界开始复制，边界之前的 `MetadataChanged` 不进入新会话 | **本次修复**：D2 按来源当前值补齐 |
| 3.2 | clone，按锚点截断 | 锚点之后的 `MetadataChanged` 被丢弃 | **本次修复**：同上，会话级状态跟随来源当前值 |
| 3.3 | branch | 新文件只有基线指针，元数据靠回放父会话基线；父会话被删除后基线连同元数据消失（`branch_child_survives_a_deleted_parent_with_its_own_records`） | **本次修复**：分叉时把缺失键写成 branch 自己的事实，此后不再依赖父会话 |
| 3.4 | 不落盘分叉（`disable_persistence`，静默型子代理） | 没有转录，`session-meta` 的任何写入都失败；`session-meta-cwd` 对它显式跳过 | **不改**：这是「不落盘会话没有元数据事实」的既有约定。要支持需要引入只存在于内存的易失投影，是独立设计 |
| 3.5 | 分叉的工作目录 | `register_forked_session` 用来源会话 **init 条目**的 cwd 写新 init；来源会话 `cd` 之后分叉，新会话落在旧目录，`created.cwd` 与 cwd 初值 hook 也随之是旧目录 | **不改，记为后续项**：涉及转录落点迁移与工作区语义，不在本次范围 |
| 3.6 | 公共 `session.created` 的标题 | 分叉会话一律报 `(session)` | **部分修复**：给出 `custom_title` 时随 `title` 参数报出；继承来的标题由随后的 `session/updated` 送达 |
| 3.7 | 子代理的权限模式 | 新 init 继承来源 init 的 `permission_mode`；权限插件因 `created` 没有 `permission_mode` 参数而不设初始模式 | **无需改动**：行为正确；D2 同时把 `permission_mode` 元数据键补齐 |
| 3.8 | clone，`full=true` | 复制全部记录，元数据随转录进入新会话 | 无丢失；D2 对它只补来源在复制之后新增的键 |

## 4. 逐文件变更

| 文件 | 变更 |
| --- | --- |
| `src/codeagent/session/fork_origin.rs`（新） | 键名常量、`ForkOrigin`、`ForkRequestParams`、`into_create_params` / `from_create_params` / `is_persistence_disabled` |
| `src/codeagent/session/mod.rs` | 声明 `pub mod fork_origin` |
| `src/codeagent/session/fork.rs` | `fork_params` 改为 `ForkOrigin::into_create_params`；`custom_title` 非空时附带 `title`，不落盘时附带 `disablePersistence`；模块文档补「created 参数」一节 |
| `src/codeagent/session_meta/session_meta/fork.rs`（新） | `inherit_fork`：读来源与目标快照、只补缺失键、逐键普通写入、失败即停 |
| `src/codeagent/session_meta/session_meta/mod.rs` | `on_session_created` 识别分叉并在 `session-meta/create` 之前调用 `inherit_fork` |
| `tests/unit/codeagent/session/fork_origin/tests.rs`（新） | 参数袋与 `ForkOrigin` 的双向转换、不落盘标记、非分叉参数不误判 |
| `tests/integration/codeagent_session_fork.rs` | `created` 参数断言补 `isFork`、`title`、`disablePersistence` |
| `tests/integration/codeagent_session_meta_fork.rs`（新） | 继承缺失键、不覆盖已有键、来源不可读不阻塞、不落盘跳过、写入失败即停、非分叉创建不继承 |

## 5. 验证

- `cargo test -p codeagent-plugin-session-management`：新增单测与集成测试全绿，既有用例不变。
- `cargo fmt -p codeagent-plugin-session-management --check`、`cargo clippy -p
  codeagent-plugin-session-management --all-targets`、`cargo doc -p
  codeagent-plugin-session-management --no-deps` 无新增告警。
- `python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`。
