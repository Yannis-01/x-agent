# CodeAgent 终端

直接运行 `codeagent` 或 `codeagent-tui` 进入欢迎界面。按 Enter 新建终端会话，输入 `/quit` 退出。使用会话功能前需启动本机服务。终端客户端默认连接 `127.0.0.1:8765`，可通过
`CODEAGENT_ADDRESS` 指定其他回环地址。终端优先使用启动器通过
`CODEAGENT_BEARER_TOKEN` 传入的令牌。未传入令牌时，终端从
系统凭据库读取当前登录会话中与回环地址匹配的短期设备令牌。

```powershell
cargo run --offline -p agent-client-tui -- new workspace-local config-default '终端会话'
cargo run --offline -p agent-client-tui -- open 'session-id'
cargo run --offline -p agent-client-tui -- maintenance
```

输入一行文字并回车即可提交。输入 `//` 可发送以 `/` 开头的文字。
`/status` 查看服务状态、持久序号和活动 Turn，`/cancel <Turn ID>` 取消，
`/resume <Turn ID>` 恢复，`/message <消息 ID>` 读取已保存的助手答复，
`/quit` 退出。

服务提供会话产物目录时，`/artifacts` 查看当前会话的产物文件标识和 SHA-256，
`/artifacts next` 查看下一页。终端产物目录仅显示元数据。

终端优先使用 SSE，也支持服务仅启用 WebSocket 的配置。断开事件流之后，
终端重新读取普通凭据并认证，再获取会话快照，从最近的持久游标继续订阅。
重连期间业务命令暂停，重连成功后须重新查看审批和通知才能确认。
`/approval` 查看当前会话审批，`/approval yes|deny|cancel` 提交所查看的决定。
`/archive` 归档当前会话，`/restore` 恢复已归档会话。归档后仍可读取会话，恢复前暂停 Turn 写入。

登录、重连和提交更新前会检查版本准入。服务明确拒绝时，终端提示回退，显示服务返回的
授权版本和下载地址后正常退出。准入查询不可用时可以继续使用。

登录后会先检查产品更新。有普通更新时可用 `/update` 查看并确认，输入
`/update check` 只查新。`/update --force`（`-f`）或 `/update apply`
直接安装可选更新，`/update prepare` 下载并暂存。

启用静默更新时，Core 优先在后台准备启动时查到的完整强更包。终端可直接进入会话，
`/update check` 会显示后台准备状态，暂存后会提示重启。

强制规则需要手动处理，或后台静默重试次数耗尽时，终端显示更新对话。回车或输入
`1` 确认，输入 `2` 或 `/quit` 退出。对话中可输入 `/update check` 重查。Core 确认
强制要求解除后恢复会话。强制查询失败或缺少明确结果时保留确认框。Core 拒绝已确认的旧
目标后，终端自动重查。目标标识发生变化时需重新确认，即使版本号相同。
下载或安装失败后可以重试。更新成功后按安装回执退出，强制更新成功时退出码为 `0`，
放弃强制更新时为 `1`。下载和安装期间的输入会被忽略。`/status` 和 `/update check`
都可查看暂存版本。

当前会话进入恢复隔离时，终端清除临时预览和操作缓存并结束会话连接。终端提示可信本机操作者使用 `codeagent-server confirm-session-recovery` 离线复验修复结果。

独立的 `maintenance` 入口从系统凭据库读取短期维护凭据。它支持 `/status`、
`/notifications` 和 `/notification-read <通知 ID>`。可写服务恢复后，使用 `open` 重新连接会话。
