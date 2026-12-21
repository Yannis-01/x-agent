## ADDED Requirements

### Requirement: 创建与查询在首条用户消息前返回 gitBranch

`POST /session` 与 `GET /session/{id}` 的会话对象 SHALL 在会话目录是 git 仓库时返回顶层 `gitBranch`，并在响应 `metadata` 中带 `git_branch`；不是仓库或游离 HEAD 时值为 `null`。首条 user 消息前会话 transcript SHALL 以内存模式运行：`create_session` 与元数据/附件等写入不创建转录文件，内存视图可读，不得因为任何非 user 写入丢失已缓存条目。

#### Scenario: 创建会话立即返回分支
- **WHEN** 在 git 仓库目录 `POST /api/v2/session?directory=<repo>`，未发送任何用户消息
- **THEN** 响应 `session.gitBranch` 与 `session.metadata.git_branch` 均为当前分支名，且不创建空会话转录文件

#### Scenario: 首条 user 消息前保持内存视图
- **WHEN** 待落盘会话在首条 user 消息前写入 cwd / 分支 / 模型 / 标题等元数据或附件
- **THEN** 这些条目按顺序留在内存 transcript 缓冲，后续读取返回内存视图且不落盘

#### Scenario: 首条 user 消息触发持久化
- **WHEN** 待落盘会话写入第一条 user 消息
- **THEN** transcript 按顺序落盘 init、全部内存缓存条目与本次 user 消息，然后切换为持久化；中途失败可保留断点重试
