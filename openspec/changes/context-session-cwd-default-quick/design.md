# 设计：会话工作目录的唯一来源是 cwd

## 1. 设计核对结论

复核的 5 份设计文档：

| # | 文档 | 与本任务相关的结论 |
| --- | --- | --- |
| 1 | `function_spec/内核/Core-Context/会话/详细设计-内核-上下文-会话管理.md` | AR-SE-10（L325）：「cwd 缺省回退 process.cwd()」；AR-SE-02（L92、L135）恢复只 `readInitEntryFromJsonl` 恢复 `permission_mode`/`workspaceID`，不查表 |
| 2 | `system_spec/内核/上下文/会话/系统设计-内核-上下文-会话-会话数据管理.md` | §session.get（L401）：「`workspace` 参数为契约保留，当前不参与定位」；§session.create（L216-261）`directory` 可选、`workspace` 可选，业务规则无目录派生；L795「转录读写（按 sessionProjectDir 定位文件）」 |
| 3 | `function_spec/tui/feature/design/context_management/session/lifecycle/design.md` | 装载/清场是 TUI 侧机制，不持有目录事实 |
| 4 | `function_spec/tui/feature/design/context_management/directory/cd/design.md` | §4：「SDK wrapper 向所有 session.* 调用注入 `directory`——不注入会让服务端回退 process.cwd()」 |
| 5 | `function_spec/tui/feature/design/context_management/directory/add-dir/design.md` | 讲的是 additional working directories（`AppState.workingDirectories`），与会话主工作目录无关 |

`grep -rn "root_path" .` → **0 命中**；`grep -rn "工作区表|workspace 表" .` → **0 命中**。设计中没有
「工作区记录 ⇄ 会话主工作目录」的映射，因此原 TODO 设想的「按 `id` 查表补全」无设计依据。

## 2. 唯一规则

| 事实 | 来源 | 缺省 |
| --- | --- | --- |
| 当前工作目录 `workspace.cwd` | 创建入参 `directory` / 恢复期 cwd 元数据事实 / 打开时覆写 | 回退 transcript init 记录 | 回退 `process.cwd()` |
| 创建时的工作目录 `original_cwd` | 转录 init 条目 / 条目顶层 | 回退 `process.cwd()` |
| 数据所在项目目录 `session_project_dir` | 由 `cwd` 推导（`projects/{sanitize(cwd)}`） | 由上面两者之一推导，永不留空 |
| 工作区标识 `workspace.id` | 创建入参 `workspace` / init 条目 `workspaceId` | 不派生任何目录 |

即：**目录只由 `cwd` 表达**；`workspace` 是契约保留标识，只记录、只回显。

## 3. 代码改动

`codeagent/session/lifecycle.rs`

- `plan_create`：`let cwd = resolve_cwd(cwd)?;` + `SessionDirectory { id: workspace_id, cwd: Some(cwd) }`。
  删除 `resolve_create_cwd` / `new_workspace` / `project_cwd`（三者只为「标识可替代目录」存在，
  且其 `InvalidInput("session directory requires at least one of id or cwd")` 与
  `InvalidInput("cwd is required until the workspace table lands")` 在设计中都无出处）。
- `restored_context`：`original_cwd = recorded_cwd.unwrap_or(resolve_cwd(None)?)`；
  `session_project_dir = config.session_project_dir(metadata_cwd.unwrap_or(original_cwd))`。
- 新增 `effective_cwd(Option<&Path>) -> Result<PathBuf, SessionError>`：登记值优先，缺席回退
  `process.cwd()`；`get_cwd` / `get_create_cwd` / `change_cwd` / `change_worktree_cwd` 共用。
- `session_data_dir`：`session_project_dir` 为空时按 `effective_cwd` 推导。
- `get_workspace`：回到「如实读出登记值」，不合成 `cwd`。
- 删除 `workspace_table_missing` / `workspace_cwd_missing`。

`codeagent/session/{registry,queries,fork}.rs`：注释改成 `NOTE(workspace-reserved)` 与设计口径，
删除「工作区表落地后…」「新的工作区表项」等措辞。

## 4. 测试策略

1. `create_with_only_a_workspace_id_uses_the_process_cwd`：只给标识时目录 = `process.cwd()`，
   项目目录与 `get_create_cwd` 同源。
2. `a_workspace_with_only_an_id_falls_back_to_the_process_cwd`：手工登记「只有标识」的旧条目，
   `get_cwd` / `get_create_cwd` / `get_session_data_dir` / `change_cwd` 旧值全部回退 `process.cwd()`；
   `get_workspace` 仍如实返回 `cwd: None`（不反查）。
3. `open_restores_a_workspace_id_without_a_recorded_cwd`：只有 `workspaceId` 的转录恢复后目录为
   `process.cwd()`，`StateRestored` 的 `cwd` 同值。
4. 既有 `cd` / 覆写 / cwd 元数据事实用例全部保持通过（证明 `cd` 语义未被改动）。

## 5. 风险与边界

- **BLOCKED(design)**：设计缺「工作区记录 → 会话主工作目录」的映射。本变更不实现，也不留下任何
  假设该映射存在的错误文案。
- 只给 `workspace` 的创建现在落到服务进程当前目录，与「不注入 `directory` 时服务端回退
  `process.cwd()`」一致；客户端若需要特定目录必须显式传 `directory`。
- 既有 `workspaces` 表与 `event_delivery::capture_directory` 的 join 不在本次范围内（它们服务于
  SSE 事件目录标签，且是本次之前就存在的实现），未改动。
