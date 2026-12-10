## ADDED Requirements

### Requirement: 项目级输入历史的追加写入

系统 SHALL 把已提交的输入按行追加到 `<config_home>/history.jsonl`，每行是一个 JSON 对象，字段为 `display`（显示文本，含 `!` `/` 等模式前缀）、`timestamp`（提交时刻的毫秒 epoch）、`sessionId`（可省略）与 `directory`（提交时的工作目录）。写入 SHALL 在目录不存在时先创建目录，并在同一次调用内完成落盘。空白输入 SHALL 被拒绝且不产生写入。

#### Scenario: 追加两条输入
- **WHEN** 对同一目录先后记录两条输入
- **THEN** 文件包含两行，顺序与调用顺序一致，每行都能被解析出 `display`、`timestamp` 与 `directory`

#### Scenario: 空白输入被拒绝
- **WHEN** 记录一条只含空白的输入
- **THEN** 返回入参错误，文件不新增行

### Requirement: 按目录过滤并按会话与时间排序

查询 SHALL 只返回 `directory` 与请求目录一致的条目（比较前忽略末尾路径分隔符），SHALL 跳过无法解析的行，SHALL 让 `sessionId` 等于请求会话的条目排在前面，其余按 `timestamp` 倒序，并按请求上限截断。时间戳相同或非有限值时 SHALL 保持稳定顺序且不 panic。

#### Scenario: 只返回本项目条目
- **WHEN** 文件里有目录 A 与目录 B 的条目，请求目录 A
- **THEN** 响应只含目录 A 的条目

#### Scenario: 当前会话优先且最新在前
- **WHEN** 条目分别属于当前会话与其它会话，且时间戳不同
- **THEN** 当前会话的条目排在前面，同一会话内时间戳大的在前

#### Scenario: 损坏行被跳过
- **WHEN** 文件中混入一行非法 JSON 或缺 `display`/`timestamp` 的行
- **THEN** 该行被忽略，其余条目照常返回

### Requirement: 输入历史查询端点

系统 SHALL 提供 `GET /api/v2/session/history`，query 使用契约 `SessionHistoryQuery`（`directory` 必填，`sessionId`、`limit`、`workspace` 可选），响应体使用契约 `SessionHistoryResponse200`（`entries[].display`、`entries[].timestamp`）。`limit` 缺省 SHALL 为 100，合法区间 SHALL 为 1 到 500，越界或 `directory` 为空 SHALL 返回 400 且错误码为 `session.invalid_request`；缺少调用者身份 SHALL 返回 401；存储不可用 SHALL 返回 500。

#### Scenario: 正常查询
- **WHEN** 携带 `directory` 请求该端点
- **THEN** 返回 200 与契约结构的 `entries` 数组，响应可被 `SessionHistoryResponse200` 原样解码

#### Scenario: 缺少 directory
- **WHEN** 请求不带 `directory`
- **THEN** 返回 400，响应体是 SDK 错误信封

#### Scenario: limit 越界
- **WHEN** 请求带 `limit=0` 或 `limit=501`
- **THEN** 返回 400，错误码为 `session.invalid_request`

#### Scenario: 未经鉴别的请求
- **WHEN** 请求没有宿主写入的调用者身份
- **THEN** 返回 401，且不读取历史文件

### Requirement: 随插件代次注册与撤销

端点 SHALL 由 `prompt-history` 插件在自己的运行代次内注册，插件退役后该路由 SHALL 不再可达（返回 404），且不残留旧数据句柄。

#### Scenario: 插件退役
- **WHEN** 插件代次被 dispose
- **THEN** 同一路径的后续请求返回 404
