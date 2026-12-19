## Why

会话工作目录切换（`cd` / Worktree 进出）成功后，`session-meta-cwd` 已把事件作用域改绑到新工作区并发布 `session-management/session/cwd_change`，但会话事实登记表只在创建 / 恢复事件里写入过目录，没有跟随 `cwd_change` 更新：

- `session-meta` 的 `SessionFactsIndex` 供 `SessionMetaUpdatedEvent`（对外 `session.updated`）外层标签使用；切到 B 后再写一条元数据，事件会投递到 B 工作区，目录标签却仍是 A，SDK 据此生成的 `info.directory` 也是 A。
- `session` 插件的 `SessionFactsCache` 在关闭 / 删除通知里带出目录，同样停留在旧目录。
- `context` 的 `SessionPublicFactsIndex` 在用量增量 `session.updated` 里带出目录，同样停留在旧目录。

需要让所有缓存当前工作目录的登记表监听 `session-management/session/cwd_change`，并在切换成功后同步更新条目目录，且不改变已有父子关系、创建时刻等事实。

## What Changes

- `session-meta` 的 `SessionFactsIndex` 增加目录更新入口，并在插件装配时用同步观察者订阅 `SessionCwdChangeEvent`，只更新已登记会话的目录标签（未登记会话不凭空造事实）。
- `session` 的 `SessionFactsCache` 增加目录更新入口与 `observe_cwd_changes` 观察者，在 `SessionPlugin::apply` 无条件注册；关闭 / 删除通知的目录标签跟随最新目录。
- `context` 的 `SessionPublicFactsIndex` 增加目录更新入口，`register_recovery` 订阅 `SessionCwdChangeEvent` 同步更新已登记会话的目录；父子关系保持不变。
- 新增单元测试覆盖三个登记表的目录更新与保留其他事实；新增插件集成测试：真实挂载事件作用域、公开事件映射记录器、会话 / 元数据 / `session-meta-cwd`，切到 B 后写元数据，同时断言公开事件路由到 B 工作区且 `SessionMetaUpdatedEvent` 的目录标签为 B、事件内容为本次写入的元数据。
- 不改契约、HTTP 路由、`bootstrap` 与其它插件；`session-meta-gitbranch`、MCP、workspace-management、ecosystem-compatibility 已经监听 `cwd_change`，无需改动。审计发现的 `hook-management` 会话 cwd 缓存位于工具扩展域，不在本次责任田内，本次不修改。
