## Purpose

规定 `cd` 切换工作目录时事件作用域改绑失败的处理语义：改绑失败必须使 `cd` 失败并保持一致状态。

## ADDED Requirements

### Requirement: 作用域改绑失败使 cd 报错并回滚

`SessionMetaCwdApi::set_cwd` 在目录、转录与 session-meta 记录切换后执行事件作用域改绑。改绑失败时 SHALL 返回 `CwdError::Migration`，SHALL NOT 发布 `session-management/session/cwd_change`；会话事件作用域 SHALL 保持原绑定，会话工作目录、转录与本次写入的 cwd 元数据记录 SHALL 回到原目录。失败后再次调用同一目标目录 SHALL 重新尝试切换，不得被同目录幂等判断跳过。

#### Scenario: 目标工作区绑定被拒绝
- **WHEN** 会话当前在 A、作用域绑定 A，切换到 B 时目标工作区观察器拒绝安装导致绑定 B 失败
- **THEN** `set_cwd` 返回 `CwdError::Migration`；cwd 与转录回到 A；cwd 元数据为 A；作用域绑定仍为 A；没有 `cwd_change` 事件

#### Scenario: 撤掉拒绝后重试
- **WHEN** 上一步失败后撤掉对 B 的拒绝，再次 `set_cwd(B)`
- **THEN** 切换成功；作用域绑定 B；cwd/转录/元数据为 B；发布一次 `cwd_change`（目录 B）

#### Scenario: 没有作用域注册表或会话未绑定
- **WHEN** 宿主没有作用域注册表，或会话尚未绑定作用域
- **THEN** 改绑端口返回成功，`cd` 按成功处理
