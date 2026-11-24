# CodeAgent 终端

先启动本机服务。终端客户端默认连接 `127.0.0.1:8765`，可通过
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

当前会话进入恢复隔离时，终端清除临时预览和操作缓存并结束会话连接。终端提示可信本机操作者使用 `codeagent-server confirm-session-recovery` 离线复验修复结果。

独立的 `maintenance` 入口从系统凭据库读取短期维护凭据。它支持 `/status`、
`/notifications` 和 `/notification-read <通知 ID>`。可写服务恢复后，使用 `open` 重新连接会话。
