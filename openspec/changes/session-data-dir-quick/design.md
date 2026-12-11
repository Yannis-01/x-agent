# 设计：会话数据目录与三 cwd 模型

## 1. 三个工作目录

| 概念 | 契约字段 / 接口 | 可变性 | 用途 |
| --- | --- | --- | --- |
| 创建目录 | `SessionContext::original_cwd` / `get_create_cwd` | 不可变（恢复时取转录 init 条目记录的目录） | worktree 退出时回到原点、跨项目恢复判定 |
| 数据所在的项目目录 | `SessionContext::session_project_dir` / `get_session_data_dir` | `cd` 迁移转录成功后随 `change_cwd` 一起更新 | 定位会话数据（转录、子代理转录、会话目录） |
| 当前目录 | `SessionContext::workspace.cwd` / `get_cwd` | 可变 | 工具、文件操作、模型请求 |

第三列的"可变性"是关键：`cd` 同时改当前目录与项目目录（数据真的搬走了），而 worktree 的临时切换只改当前目录（数据留在原地，会话历史不随 worktree 分裂）。因此数据目录不能从当前目录现算，要有自己的落点；这个落点已经有字段，就是 `session_project_dir`，不改名，只把语义收紧为"数据所在的项目目录"。

## 2. 契约仓改动（CodeAgentContracts，PR #73）

文件：`crates/context-management-contracts/src/session/session/{api.rs,types.rs}` 与 `CHANGELOG.md`。

1. `SessionContext::session_project_dir` 保持名字与类型（`PathBuf`），语义收紧为"会话数据所在的项目目录"：
   - 创建/恢复时由当时的工作目录推导（`{data-dir}/projects/<sanitize(工作目录)>`）；
   - `cd` 在转录迁移成功后经 `change_cwd` 与当前工作目录一起更新；
   - worktree 的临时切换只改当前工作目录、不动它。
   - 选这个而不是新增 `data_cwd` 字段：两者是一一对应的派生关系，并存只会留下两个都会过期的字段。
2. 新增 `SessionApi::get_session_data_dir(session_id) -> Result<PathBuf, SessionError>`。
   - 返回 `session_project_dir` 下的 `<session_id>` 子目录（即 `<data-dir>/projects/<sanitize(工作目录)>/<session_id>/`）的**绝对路径**；转录文件是与它同级的 `<session_id>.jsonl`。
   - 只做路径运算：不创建目录、不校验存在、不扫描项目目录。
   - **带缺省实现**返回 `Err(SessionError::Internal("get_session_data_dir is not supported"))`，与 `get_create_cwd` / `get_workspace` 的既有约定一致：契约先合入时，尚未跟进实现的消费方仍能构建。
3. `change_cwd` 的语义：更新当前目录与 `session_project_dir`，返回变更前的当前目录；调用方（`session-meta-cwd`）在转录迁移成功后调用。文档同时写明 worktree 的临时切换不得走本方法（`TODO(worktree-cwd)`）。
4. `SessionDirectory::cwd` 与 `get_create_cwd` 的文档按三个工作目录重新表述。

## 3. Core 侧实现（session-management）

- `lifecycle.rs::new_context`：新建会话 `session_project_dir = config.session_project_dir(cwd)`（由创建目录推导）。
- `lifecycle.rs` 的恢复路径：`session_project_dir = config.session_project_dir(original_cwd)`；工作区只有 `id` 时留空。
  - 已知差异：R36 采纳来的旧转录可能落在别的项目目录，此时字段仍是记录目录。与改动前行为一致，不扩大范围。
  - 已知边界（与 `get_cwd` 同一处限制）：`cd` 之后重启，转录 init 条目里只有创建目录，因此重开时项目目录回到创建目录，而转录实际在 `cd` 目标目录的项目目录下。要消掉它需要把项目目录落进转录或元数据（另立跟进项），本次不做。
- `lifecycle.rs::change_cwd`：`entry.context.session_project_dir = config.session_project_dir(&target_dir)`，与 `workspace.cwd` 一起更新。
- `lifecycle.rs::session_data_dir`：读 `session_project_dir`，空 → `Internal`（`TODO(workspace-table)`），否则 `join(session_id)` 再取 `std::path::absolute`。
  - 绝对路径的由来：配置根目录可能来自相对的环境变量或当前目录回退，`std::path::absolute` 不落盘即可给出绝对形式；失败映射为 `Internal`。
- `session.rs`：`impl SessionApi` 里加一行转发，模块文档补方法名。

## 4. 测试策略

1. 单元（`tests/unit/codeagent/session/lifecycle/tests.rs`）：真实 `Session` + 内存转录。
   - 数据目录 = `session_project_dir/{sid}`，`cd` 之后跟着走、创建目录不变；
   - 只认 `session_project_dir`：把 `workspace.cwd` 改到别处（模拟 worktree）后数据目录不动；
   - 未登记 → `NotFound`；工作区只有 `id` → `Internal`。
2. 集成（`tests/codeagent_session.rs`）：创建、`change_cwd` 与 `open_session` 覆写当前目录三条路径上的目录状态。
3. 黑盒（`tests/plugin/session_data_dir.rs`）：真实插件栈（真实 jsonl 后端 + 真实会话 + 真实 `cd`）。断言数据目录与转录文件实际所在的项目目录一致；`cd` 后转录在新目录、旧位置不再留文件；数据目录跟着搬。
4. 门禁：`cargo check --workspace --all-targets --locked`、`cargo clippy`、`cargo doc --no-deps`、`cargo fmt`、`python -B scripts/check_test_layout.py`。

## 5. 合入顺序

契约先合入：新方法带缺省实现、字段名不变，Core 现有构建不受影响。Core 侧实现与锁文件刷新随后提交（本仓分支基于 `session-workspace-cwd`，等其合入后差异只剩本次提交）。

## 6. 本地联调

Core 仓用 `[patch."https://gitcode.com/rit-cac/CodeAgentContracts.git"]` 把契约包指向位于同一基线提交（`b9e9ab0`）上的本地契约工作树，并在其上叠加本次契约改动；验证完成后移除 `[patch]` 与锁文件改动。
