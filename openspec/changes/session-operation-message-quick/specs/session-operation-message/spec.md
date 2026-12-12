## Purpose

规定编辑操作（替换、插入、删除、回退、压缩）在转录里的落盘形态，以及操作区间按 `is_persist` 收拢的规则。操作是顶层 `type=operation` 的转录条目，操作种类写在顶层 `subtype`；内存视图与落盘转录可以不一致，重放后得到同一份可见历史。

## ADDED Requirements

### Requirement: 编辑操作是顶层 `type=operation` 的转录条目

替换、插入、删除、回退与压缩 SHALL 各写一条顶层 `type` 为 `operation` 的转录条目，操作种类 SHALL 写在顶层 `subtype`，取值为 `insert`、`delete`、`replace`、`rewind` 或 `compact`。

操作载荷 SHALL 平铺在条目顶层：

- 区间类操作（`delete`、`replace`、`compact`）用 `from` / `to` 标注区间起止消息的 uuid；
- 锚点类操作（`insert`、`rewind`）用 `anchor` 标注锚点消息的 uuid；
- 替换或插入的新消息放在 `with` 数组里，每项是一条完整的消息条目。

缺省的字段 SHALL 不出现在条目里。

#### Scenario: 替换

- **WHEN** 会话把 `[b, c]` 替换为新消息 `x`
- **THEN** 转录里多出一条 `type=operation`、`subtype=replace` 的条目，`from` 是 `b` 的 uuid，`to` 是 `c` 的 uuid，`with` 是 `[x]`

#### Scenario: 删除

- **WHEN** 会话删除 `[a, c]`
- **THEN** 转录里多出一条 `type=operation`、`subtype=delete` 的条目，`from` 是 `a` 的 uuid，`to` 是 `c` 的 uuid，不带 `anchor` 与 `with`

#### Scenario: 插入

- **WHEN** 会话在 `c` 之前插入 `x`
- **THEN** 转录里多出一条 `type=operation`、`subtype=insert` 的条目，`anchor` 是 `c` 的 uuid，`with` 是 `[x]`

#### Scenario: 回退

- **WHEN** 会话回退到 `b`（移除 `b` 及其之后的消息）
- **THEN** 转录里多出一条 `type=operation`、`subtype=rewind` 的条目，`anchor` 是 `b` 起第一条持久化消息的 uuid

### Requirement: 操作的落盘区间按 `is_persist` 收拢

操作 SHALL 只把 `is_persist` 为真的消息纳入落盘区间：

- 区间类操作的 `from` / `to` SHALL 取区间内第一条与最后一条持久化消息的 uuid；
- 锚点类操作的 `anchor` SHALL 取锚点起第一条持久化消息的 uuid；
- `with` SHALL 只包含 `is_persist` 为真的新消息；
- 区间内没有持久化消息、替换的新消息也都不持久化时，操作 SHALL 不写转录条目。

`replace` 在区间内没有持久化消息但存在持久化新消息时 SHALL 退化为 `insert`，锚点取区间之后第一条持久化消息（没有则追加到末尾）。

#### Scenario: 区间里有不持久化消息

- **WHEN** 消息 `a`、`b`、`c` 中只有 `b` 的 `is_persist` 为假，会话删除 `[a, c]`
- **THEN** 内存视图删掉三条，转录里的操作条目仍是 `delete`，`from` 是 `a` 的 uuid、`to` 是 `c` 的 uuid

#### Scenario: 替换收拢到持久化区间

- **WHEN** 消息 `a`、`b`、`c`、`d` 中只有 `b`、`c` 的 `is_persist` 为真，会话把 `[a, d]` 替换为 `x`
- **THEN** 转录里的操作条目是 `replace`，`from` 是 `b` 的 uuid、`to` 是 `c` 的 uuid，`with` 是 `[x]`

#### Scenario: 区间内没有持久化消息

- **WHEN** 消息 `a`、`b` 的 `is_persist` 都为假，会话把 `[a, b]` 替换为持久化的 `x`
- **THEN** 转录里的操作条目是 `insert`，`with` 是 `[x]`，且没有 `from` / `to`

#### Scenario: 全部不持久化

- **WHEN** 区间内的消息全部不持久化，替换的新消息也全部不持久化
- **THEN** 转录里不写操作条目，内存视图照常推进修订

### Requirement: 读取同时兼容三种操作条目形态

读取侧 SHALL 把 `type=operation`、`type=op` 与 `type=system` 加 `subtype=v2op` 三种条目都识别为操作条目。

新形态 SHALL 从顶层 `subtype` 读操作种类、从顶层 `from` / `to` / `anchor` / `with` 读载荷；`subtype` 不是已知操作种类时 SHALL 回退到 `op` 对象里的 `kind` 与载荷。未知操作种类 SHALL 记一条诊断并跳过该条目，视图保持条目之前的状态。

#### Scenario: 重放新形态

- **WHEN** 转录里有一条 `type=operation`、`subtype=delete` 的条目
- **THEN** 重放按 `from` / `to` 删除区间，视图与写入时一致

#### Scenario: 重放升级前的形态

- **WHEN** 转录里是 `type=system` 加 `subtype=v2op`、载荷在 `op` 对象里的旧条目
- **THEN** 按 `op.kind` 与 `op.from` / `op.to` / `op.anchor` / `op.with` 照常重放

#### Scenario: 压缩边界片段复制

- **WHEN** 以压缩边界为起点 fork 新会话
- **THEN** 复制出的操作条目清掉指向源会话被压缩记录的 `from` / `to`，边界与摘要仍在视图中
