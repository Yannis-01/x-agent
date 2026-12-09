## Purpose

规定用户命名对未在本进程打开的会话同样生效。

## ADDED Requirements

### Requirement: User titles reach sessions that are not open in this process

`save_custom_title` 以 `TitleSource::User` 调用时 SHALL 对未在本进程打开的会话（服务重启后尚未加载，或已经关闭）同样生效；以 `TitleSource::Auto` 调用时 SHALL 保持只接受活跃会话。

#### Scenario: Rename a session that was never opened
- **WHEN** 会话只有转录、在本进程没有活跃登记，以 `TitleSource::User` 调用 `save_custom_title("Renamed")`
- **THEN** 调用成功，`get_title` 返回 `Some("Renamed")`
