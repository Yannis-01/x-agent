## Why

`cd` 切换目录后的工作区作用域改绑当前只是尽力而为：`CwdScopeSwitch::switch_workspace` 返回 `()`，生产实现 `CordisScopeSwitch` 在绑定新工作区失败时把作用域恢复回旧目录并记 warn，但 `cd` 仍返回成功。结果是会话目录已经是 B、作用域却在 A，B 的后续公开事件可能投到 A；再重试 `cd B` 时，又因为当前目录已经是 B 被幂等分支跳过，无法恢复。

## What Changes

- `CwdScopeSwitch::switch_workspace` 改为返回 `Result<(), String>`；接口约定失败时保持原绑定。
- 生产实现 `CordisScopeSwitch` 在绑定新工作区失败时：返回错误并把原工作区恢复；恢复失败时同样返回错误并在日志记录原因。
- `SessionMetaCwd::set_cwd_locked` 把作用域改绑纳入 `cd` 的成功条件：改绑失败时回滚会话目录、转录与已写入的 session-meta 记录到原目录，不发 `session/cwd_change`，返回 `CwdError::Migration`，保持原绑定并允许重试。
- 新增业务单测与插件装配测试，覆盖作用域观察者拒绝 B 后 `cd` 报错、状态回滚、撤掉拒绝后重试成功并改绑到 B。
- 同步更新模块文档与 `CwdError::Migration` 的契约注释。
