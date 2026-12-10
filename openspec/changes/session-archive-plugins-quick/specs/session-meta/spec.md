## Purpose

规定 session-meta 对未在本进程打开的会话的离线写入，以及普通写入的活跃会话门闩保持不变。

## ADDED Requirements

### Requirement: Detached writes reach sessions without an active registration

session-meta SHALL 提供离线写入 `set_session_meta_detached` 与 `delete_session_meta_key_detached`：会话未在本进程登记时 SHALL 照常对齐投影、触发 `pre/session-meta-change`、追加 `MetadataChanged` 并刷新 projection-cache，但 SHALL 不在内存里保留该会话的投影。会话已登记时行为 SHALL 与普通写入相同。

#### Scenario: Write to a session that was never registered
- **WHEN** 会话只有转录、在本进程没有活跃登记，调用 `set_session_meta_detached`
- **THEN** 转录里新增一条 `MetadataChanged`，projection-cache 里有对应的行，新的 session-meta 实例读取得到新值，对外发布一次 `session/updated`

#### Scenario: Session is closing
- **WHEN** 会话已登记且正在关闭，调用 `set_session_meta_detached`
- **THEN** 返回 `NotActive`，没有追加任何事实

### Requirement: Regular writes still require an active registration

普通的 `set_session_meta` 与 `delete_session_meta_key` SHALL 保持只接受活跃登记的会话；未登记或正在关闭的会话 SHALL 返回 `NotActive` 且不追加事实。

#### Scenario: Regular write to an unregistered session
- **WHEN** 会话在本进程没有活跃登记，调用 `set_session_meta`
- **THEN** 返回 `NotActive`，转录里没有新增事实
