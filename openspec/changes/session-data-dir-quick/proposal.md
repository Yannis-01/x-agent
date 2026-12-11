# 会话数据目录：三 cwd 模型与 get_session_data_dir

## 背景与问题

会话插件把"工作目录"当成一个概念用，但实际有三件不同的事：

- 创建会话时的目录（恢复 worktree 时要回到它）；
- 会话数据（转录、子代理转录、会话目录）实际存储所在的项目目录；
- 当前运行状态目录（工具与文件操作按它走，`cd` 与 worktree 切换都改它）。

其中"数据放在哪"一直没有接口可查：`SessionContext::session_project_dir` 是创建时算好的一次性缓存，调用方无法判断它是否还对应磁盘上的实际位置，也没有一个明确的查询入口。工作目录一旦变化（`cd` 迁移转录、以后 worktree 临时切换），这个缓存就可能和真实位置脱钩。

## 目标

- 明确三个工作目录的概念与接口：创建目录 `get_create_cwd`、数据所在的项目目录 `get_session_data_dir`、当前目录 `get_cwd`。
- 沿用已有的 `session_project_dir` 字段（不改名、不加新字段），把语义收紧为"数据所在的项目目录"，并在 `cd` 迁移转录后随当前目录一起更新。
- `get_session_data_dir` 返回**绝对路径**，且只做路径运算、不创建目录。
- 契约新增的函数带缺省实现（返回 `Err(Internal)`），契约先合入时 Core 侧不会构建失败。

## 范围外

- worktree 的临时切换入口（`SessionWorktreeApi` 仍是桩）：这里只把语义定清并留 `TODO(worktree-cwd)`，不实现切换本身。
- 被采纳到其他项目目录的旧转录（R36）不做目录校正。
- 不改 HTTP 传输层，不新增端点。

## 验收

- `SessionApi::get_session_data_dir` 在真实插件栈上返回的目录，与转录实际落盘的项目目录一致；`cd` 之后两者一起搬到新目录。
- 当前目录被临时切走而项目目录不变时，数据目录不变。
- 未登记会话返回 `NotFound`；工作区只有 `id` 时返回 `Internal`。
- 契约仓与 Core 仓各自通过 fmt / clippy / doc / 相关测试。
