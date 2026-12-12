## Why

`cd` 目前把请求里的目录原样当成目标：TUI 里输入 `/cd ../` 时，客户端把 `../` 拼到会话当前目录后面，服务端收到的已经是 `D:\repo\worktrees\x\..` 这样的绝对路径。目录校验只看「绝对、存在、是目录」，既有的 `same_directory` 又用 `canonicalize` 比较，所以请求能成功，但 `..` 被原样记进会话工作目录——TUI 里表现为「切到 `xxx/..`」，会话并没有真的落到父目录的规范写法上。

后果是三处取值不一致：会话工作目录与状态栏显示非规范路径；`session-meta` 的 `cwd`、`session/cwd_change` 事件与 `projects/{sanitize(cwd)}` 项目目录名都按带 `..` 的写法生成，同一个真实目录可能对应两个项目目录；后续再按规范写法 `cd` 到同一目录时，幂等判定认为没变化，非规范写法就一直留在记录里。

## What Changes

- `cd` 在目录校验阶段解析目标目录：先按字面消解 `.` 与 `..`（与 shell 的逻辑工作目录一致，不跟随符号链接、不改盘符与大小写）；字面结果不是现存目录时退回真实路径（解析符号链接，去掉 Windows 的 `\\?\` 前缀）。
- 解析结果统一用于信任判定、`SessionApi::change_cwd`、session-meta 的 `cwd` 写入、转录迁移与 `session/cwd_change` 事件；响应里的 `directory` 与 `session.directory` 也是解析后的路径。
- 相对路径仍按契约拒绝（400，`session.invalid_request`），解析只作用于合法的绝对路径。

## Capabilities

### New Capabilities

- `session-cwd-resolve`：`cd` 目标目录的解析规则，以及解析结果在状态、记录、事件与响应里的一致性。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

改动位于 `crates/core/plugins/context-management/session-management`（`session_meta_cwd` 的校验、模块文档与单测）与 `crates/core/contracts/context-management-contracts`（`SessionMetaCwdApi::set_cwd` 与 `CwdChange` 的文档说明解析语义）。不改 wire DTO、HTTP 状态码与错误码；`cd` 成功时响应结构不变，只有 `directory` / `session.directory` 的取值变成规范写法。历史会话里已经写入的非规范 `cwd` 不改写，`same_directory` 的规范化比较继续保证幂等。
