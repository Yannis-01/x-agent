## Context

工作目录在会话里有两个语义：

- 创建时的工作目录（`original_cwd`）：不可变，`get_create_cwd` 与导出/详情用它；
- 当前工作目录（`workspace.cwd`）：`cd` 改它，工具默认目录、`get_cwd`、按 cwd 解析的配置用它。

持久事实：

- 转录 init 条目顶层 `cwd`：创建时目录；
- 转录 `MetadataChanged` 条目（`type=system`、`subtype=metadata_changed`）里
  `plugin_name=session-meta-cwd`、`name=cwd` 的 `value`：每次 `cd` 后的当前目录。
  `session-meta` 的 SQL 表与内存投影都是这条事实的可重建缓存。

现状缺陷（均在 `crates/core/plugins/context-management/session-management`）：

1. `codeagent/session/lifecycle.rs` 的 `restore` 只收集 init 与消息，`restored_context` 用
   `init.cwd` 初始化 `workspace.cwd`、`original_cwd` 与 `session_project_dir`；`cwd` 覆写是唯一
   能改动当前目录的入参。`MetadataChanged` 条目被投影成 `Projected::Other` 丢掉。
2. `codeagent/session/queries.rs` 的 `Listed::directory` 与 `Facts::from_init` 只读 init 目录；
   `check_cross_project_resume` 用创建目录比较（本次保持既有语义，不改）。
3. `codeagent/session_meta_cwd` 已经把 `cd` 写进 session-meta，但只有 create 钩子的判等读取
   这个字段，恢复链路从不读取。

约束：

- `session-meta-cwd` 负责 cwd 的写入语义，`session` 核心只把 cwd 当会话自身属性（AR-CW-06）；
  恢复链路不新增对 `SessionMetaService` 的依赖，直接投影 open 时已经读到的转录记录。
- 查询层已有 `session_metas`（`get_session_metas` 按字段名展开），不额外读全文转录。
- 日志不写本机路径；恢复失败按既有降级口径处理。

## Goals / Non-Goals

**Goals:**

- reopen 后的当前目录 = 转录里最后一次 cwd 元数据事实；没有事实时回退 init 目录。
- 恢复后的数据目录跟随磁盘事实（最后目录），与 `cd` 迁移后的实际位置一致。
- 未登记会话的查询目录使用同一口径（当前目录优先）；跨项目判定保持既有语义。
- 旧转录（无 cwd 事实）、`disable_persistence`、未落盘会话行为不变。

**Non-Goals:**

- 不改契约 crate、wire DTO、OpenAPI、HTTP 路由。
- 不改 `cd` 的写入语义（继续写 `MetadataChanged` 事实与 session-meta 投影）。
- 不改 `bootstrap`、不新增 Cordis Service 槽、不新增插件依赖。
- 不把 `cd` 的目录写进 init 条目，也不改写历史转录。

## Decisions

### 事实源与优先级

恢复当前目录的优先级：

1. `open_session` 的 `cwd` 覆写（调用方显式指定，只改当前目录）；
2. 转录里最后一次 cwd 元数据事实（`MetadataChanged`，`plugin_name=session-meta-cwd`、
   `name=cwd`、非删除、字符串值）；
3. init 条目记录的目录（旧转录兼容）；
4. 当前进程目录（新建/恢复都没有目录时的既有约定）。

`original_cwd` 与 `get_create_cwd` 始终取 init 记录，不参与上面的优先级。

### 数据目录

`session_project_dir` 按“磁盘事实目录”推导：有 cwd 元数据事实时取事实目录（`cd` 已把握手与
会话目录迁到那里），否则取 init 记录目录。显式覆写不参与数据目录推导（覆写只改变当前目录，
数据仍在事实所在的项目目录下）。

### 解析位置

在 `codeagent/session/codec.rs` 增加 cwd 元数据的常量与条目解析函数（区分“不是 cwd 事实”、
“目录被清空”与“新目录”），`restore` 顺序扫描覆盖，取最后一条。`session_meta_cwd` 的
`PLUGIN_NAME` / `CWD_FIELD` 改为引用同一常量，避免两处字面量漂移。

查询层在 `codeagent/session/queries.rs` 抽一个“当前目录”函数：会话元数据里有非空 `cwd`
字符串时用它，否则用 init 目录；`Listed::directory`、`Facts::from_init` 与
`check_cross_project_resume` 共用。

### 文件结构

| 文件 | 职责 |
|---|---|
| `codeagent/session/codec.rs` | cwd 元数据常量与 `MetadataChanged` 条目解析 |
| `codeagent/session/lifecycle.rs` | `restore` 收集 cwd 事实；`restored_context` 应用优先级与数据目录 |
| `codeagent/session/queries.rs` | 未登记会话的当前目录（列表、详情） |
| `codeagent/session_meta_cwd/session_meta_cwd.rs` | 常量复用，不改行为 |
| `tests/unit/codeagent/session/lifecycle/tests.rs` | 恢复优先级、旧数据回退、覆写与数据目录 |
| `tests/integration/codeagent_session.rs` | 真实条目编码的 reopen / 查询 |

### 测试策略

- 单元：init-only（旧数据）回退；cwd 事实覆盖 init；删除事实回退；覆写优先且不改数据目录。
- 集成：用 `entry_value(EntryInput::MetadataChanged(...))` 生成真实磁盘形态，验证
  `open_session`、`get_session`、`list_sessions`。
- 黑盒：启动真实 Core，创建会话 → `POST /session/{id}/cd` → 重启 Core →
  `GET /session/{id}` 与再次 `cd` 的幂等结果断言最后目录。
