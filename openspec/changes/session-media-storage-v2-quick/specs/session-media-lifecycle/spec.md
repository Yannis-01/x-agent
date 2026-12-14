## Purpose

规定会话关闭/删除事件与媒体组件的接线。

## ADDED Requirements

### Requirement: Plugin subscribes to session lifecycle events

`SessionMediaPlugin` SHALL 在 `apply` 中订阅 `SessionClosedEvent` 与 `SessionDeletedEvent`，使用全局监听；订阅失败时插件 SHALL NOT 进入 active。

#### Scenario: Mount and close
- **WHEN** 挂载插件并发布 `SessionClosedEvent`
- **THEN** 服务保持可用，该会话缓存被清空

#### Scenario: Mount and delete
- **WHEN** 挂载插件并发布 `SessionDeletedEvent`
- **THEN** 该会话媒体目录被删除
