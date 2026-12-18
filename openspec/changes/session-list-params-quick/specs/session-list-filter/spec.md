## ADDED Requirements

### Requirement: 会话列表的筛选参数全部生效

`GET /session` SHALL 让契约声明的每一个筛选参数产生明确效果：`directory` 精确匹配会话目录，
`path` 匹配该目录及其子目录，`roots` 只保留没有父会话的会话，`includeWorktrees` 把目录所在仓库
的主检出一并视为匹配目录，`excludeTeam` 剔除带团队归属的会话。未给出的参数 SHALL NOT 改变列表
内容。工作树展开 SHALL 只读 git 的落盘布局，SHALL NOT 调用 Git 服务或执行 git 命令；目录不是 git
仓库或读不到 git 布局时 SHALL 退化为只匹配该目录本身，SHALL NOT 返回错误。

#### Scenario: 只列根会话
- **WHEN** 请求 `GET /session?roots=true`，列表里有主会话与按父会话派生的会话
- **THEN** 响应只包含没有 `parentID` 的会话

#### Scenario: 按目录前缀过滤
- **WHEN** 会话目录分别是 `/proj` 与 `/proj/sub`，请求 `GET /session?path=/proj`
- **THEN** 两条会话都出现在响应里；`path=/proj/sub` 时只有后者出现

#### Scenario: 包含工作树
- **WHEN** `directory` 指向一个 git 仓库主检出，该仓库有一个 linked worktree，两者都有会话，
  请求 `GET /session?directory=<主检出>&includeWorktrees=true`
- **THEN** 两个目录下的会话都出现在响应里；`includeWorktrees=false` 时只有主检出下的会话

#### Scenario: 非 git 目录不展开
- **WHEN** `directory` 不是 git 仓库，请求带 `includeWorktrees=true`
- **THEN** 返回 `200`，内容与 `includeWorktrees=false` 相同

#### Scenario: 剔除团队会话
- **WHEN** 一个会话登记过团队归属字段，请求 `GET /session?excludeTeam=true`
- **THEN** 该会话不出现在响应里；`excludeTeam=false` 时出现

### Requirement: 会话列表的分页与时间参数按契约的数值形状接收

`GET /session` SHALL 按契约接受 `start` / `end` / `limit` / `offset` 的 JSON number 形状：整数与
小数 SHALL 都被接受，`start` / `end` SHALL 按 epoch 毫秒向下取整，`limit` SHALL 向下取整成条数。
负数、非有限值与超出目标类型范围的值 SHALL 返回 `400`，错误码 `session.invalid_request`，且
SHALL NOT 出现在响应里的其他阶段。

#### Scenario: 小数被接受
- **WHEN** 请求 `GET /session?start=1.5&limit=10.5`
- **THEN** 返回 `200`，按 `start=1` 毫秒、`limit=10` 条处理

#### Scenario: 负数被拒绝
- **WHEN** 请求 `GET /session?offset=-1` 或 `GET /session?start=-1`
- **THEN** 返回 `400`，错误码 `session.invalid_request`

#### Scenario: 非数字被拒绝
- **WHEN** 请求 `GET /session?limit=abc`
- **THEN** 返回 `400`，错误码 `session.invalid_request`

### Requirement: 当前会话可从列表里剔除

`GET /session` SHALL 接受 `excludeCurrentSession`：为 `true` 时，`ActiveSessionService` 记录的
当前会话 SHALL NOT 出现在响应里。剔除 SHALL NOT 破坏分页语义：给出 `limit` 时响应 SHALL 仍然按
同一偏移取满 `limit` 条（被剔除的会话不占本页名额），没有当前会话或没有激活过会话时响应 SHALL
与 `false` 一致。

#### Scenario: 剔除当前会话且不短页
- **WHEN** 有两条会话、其中一条是当前活跃会话，请求
  `GET /session?excludeCurrentSession=true&limit=1`
- **THEN** 响应只包含非当前会话，且恰好一条

### Requirement: 会话 ID 只校验能不能当文件名

所有接收会话 ID 的端点与存储入口 SHALL 只校验该 ID 能否直接作为单段文件名（也是单段目录名）使用，
SHALL NOT 校验 UUID 形状或其他形状：任何非空、可作文件名的字符串都是合法会话 ID。非法 ID SHALL
返回 `400`，错误码 `session.invalid_request`，且 SHALL NOT 触碰磁盘。

#### Scenario: 非 UUID 形状的 ID 被接受
- **WHEN** 用一个不存在但可作文件名的 ID（例如 `custom-session`、`我的会话`）请求会话详情
- **THEN** 不返回 400：会话不存在时返回 `404`

#### Scenario: 穿越与保留名被拒绝
- **WHEN** 用 `../escape`、`a/b`、结尾是点的 `trailing.` 或 Windows 保留名 `CON` 作为会话 ID
- **THEN** 返回 `400`，错误码 `session.invalid_request`
