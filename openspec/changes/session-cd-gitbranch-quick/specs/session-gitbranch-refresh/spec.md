## ADDED Requirements

### Requirement: `cd` 返回前同步刷新 git 分支

会话 `cd` 成功后 SHALL 在响应返回前按新目录刷新 `session-meta-gitbranch` 的 `git_branch` 元数据：
新目录是含分支的 git 仓库时写入当前分支名，处于游离 HEAD 时写入 `null`；探测失败或 git 服务缺席
时 SHALL 保持原元数据不动且不影响 `cd` 成功。紧随 `cd` 的 `GET /session` SHALL 读到与新目录一致
的分支，不依赖事件异步刷新完成。

#### Scenario: cd 到另一分支仓库
- **WHEN** 已落盘会话在工作区 A（分支 `branch-a`）执行 `cd` 到工作区 B（分支 `branch-b`）
- **THEN** `cd` 返回时元数据 `git_branch` 已是 `branch-b`，立即 `GET /session` 返回 `gitBranch: "branch-b"`

#### Scenario: cd 到游离 HEAD
- **WHEN** 会话 `cd` 到处于游离 HEAD 的仓库
- **THEN** `cd` 返回时元数据 `git_branch` 为 `null`，`cd` 响应与立即查询的 `gitBranch` 均为 `null`

### Requirement: `session.cd` 响应携带与查询一致的会话字段

`POST /session/{id}/cd` 的 `session` 对象 SHALL 经与 `GET /session` 相同的 `post/session/get`
waterfall 投影：`gitBranch`、`firstPrompt`、`customTitle` 等由会话元数据/领域插件补齐的字段在响应
中与随后查询一致；`parentType` 等既有会话字段保持输出。可选字段缺省时省略，不输出非法 `null`。

#### Scenario: cd 响应带更新后的 gitBranch
- **WHEN** 会话从 `branch-a` 仓库 `cd` 到 `branch-b` 仓库
- **THEN** 响应 `session.gitBranch` 为 `"branch-b"`，`session.metadata.git_branch` 为 `"branch-b"`，`session.directory` 为新目录

### Requirement: Worktree 进入/退出/恢复同步维护 git 分支

进入 Worktree SHALL 在返回前把会话 `gitBranch` 记录为 Worktree 记录中的分支；退出（keep/remove）
SHALL 在返回前按切回的原目录刷新分支。会话恢复时，若 Worktree 恢复把运行时目录切到 Worktree，
最终 `gitBranch` SHALL 稳定为 Worktree 分支，不得被按恢复载荷原始目录进行的异步探测回写覆盖。
同一会话的分支刷新与记录 SHALL 串行执行，重复写入相同值 SHALL 幂等跳过。

#### Scenario: 进入与退出 Worktree
- **WHEN** 会话进入 Worktree 并立即查询，随后 `exit keep`
- **THEN** 进入返回后的查询 `gitBranch` 为 Worktree 分支；退出返回后的查询 `gitBranch` 回到原目录分支

#### Scenario: 重启恢复 Worktree
- **WHEN** 会话处于 Worktree 时关闭并在同一数据目录重开、打开该会话
- **THEN** Worktree 恢复完成后 `gitBranch` 为 Worktree 分支，等待异步任务执行后仍保持该值
