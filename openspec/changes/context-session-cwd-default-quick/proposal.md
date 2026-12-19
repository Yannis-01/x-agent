## Why

`session` 插件里 13 处 `TODO(workspace-table)` 写的是同一句推测：「工作区表落地后按 `id` 查表补全
`cwd` / 项目目录」。按设计复核，这句话**没有设计依据**：

- 设计里没有「工作区表」这一概念，`root_path` 在设计文档中零命中；
- `workspace` 在设计中被明确规定为**契约保留、当前不参与定位**，`workspaceID` 只是创建入参与
  `SessionResponse` 的可选回显字段；
- 工作目录的唯一缺省规则是 **cwd 缺省回退 `process.cwd()`**。

但代码把这个推测实现成了硬行为：只给工作区标识时创建会话直接报
`cwd is required until the workspace table lands`，恢复只有 `workspaceId` 的转录时 `cwd`、创建时
的工作目录与数据目录全为空，读取链路报 `workspace table lookup is not implemented`。**这三处错误
文案与这套「查表补全」假设都不在设计里**，属于照 TODO 猜测出来的实现。

本变更把推测删掉，按设计收敛为一条规则：会话目录只由 `cwd` 表达，缺省回退 `process.cwd()`。

## What Changes

- 创建会话：`directory` 可选，缺省回退 `process.cwd()`；`workspace` 只作为标识记录，不参与目录
  定位。删除 `resolve_create_cwd` 的工作区分支、`new_workspace`、`project_cwd` 三个只为「标识可
  替代目录」而存在的函数。
- 恢复会话：`workspaceID` 只按转录 init 条目恢复标识；转录没有任何记录目录时回退
  `process.cwd()`，`session_project_dir` 因此总能由工作目录推导，不再留空。
- 读取链路：`get_cwd` / `get_create_cwd` / `get_session_data_dir` / `change_cwd` /
  `change_worktree_cwd` 在登记值缺席时统一回退 `process.cwd()`；删除
  `workspace_table_missing` / `workspace_cwd_missing` 两个自造错误与「表未落地」措辞。
- `get_workspace` 只如实读出登记值，不按标识反查目录（上一版曾在这里合成 `cwd`，属无依据改动，
  本次删除）。
- 13 处 `TODO(workspace-table)` 与 3 处测试同义注释改成设计口径的 `NOTE(workspace-reserved)`。

## Capabilities

### New Capabilities

- `session-cwd-default`：会话工作目录的唯一来源是 `cwd`；缺省回退 `process.cwd()`；工作区标识是
  契约保留字段，不参与目录定位。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

- 代码：`crates/core/plugins/context-management/session-management` 的
  `codeagent/session/{lifecycle,registry,queries,fork}.rs` 与
  `tests/unit/codeagent/session/lifecycle/tests.rs`；另修复同 crate 内一处既存合并残留
  （`tests/codeagent_compact_auto/abort.rs` 重复的 `..Default::default()`，不修则该测试目标无法编译）。
- 契约：不改。`SessionApi` / `SessionError` 签名、wire DTO、HTTP 路由都不动；只删除自造的内部错误文案。
- `bootstrap` 与其他插件：不改。
- 行为变化：
  - 只给 `workspace`、不给 `directory` 的创建从「400 `InvalidInput`」变成成功，目录为服务进程当前目录；
  - 只有 `workspaceId` 的旧转录恢复后目录不再是空路径；
  - 工作区标识与目录彻底解耦（与设计「契约保留，当前不参与定位」一致）。
- **BLOCKED(design)**：「按工作区记录补全会话主工作目录」这一诉求在设计中没有对应章节（无工作区表、
  无 `root_path`）。若产品确实要引入该映射，需要先补设计；在此之前不实现。
