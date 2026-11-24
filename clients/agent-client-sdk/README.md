# CodeAgent 本机客户端

SDK 通过公开的 HTTP、SSE 和 WebSocket 使用 CodeAgent。连接地址必须是 IP 回环地址。短期令牌通过受信任的启动器传入，SDK 放入 Bearer 请求头。

## Rust SDK

- `Client::connect` 检查协议主版本。
- `create_session`、`submit_turn`、`cancel_turn` 和 `resume_turn` 接受公共命令 DTO，保留请求 ID、幂等键和版本。
- `create_branch` 返回绑定会话的分支，可交给 `submit_turn_in_branch`。指定分叉事件时同时提供父分支，省略分叉事件则从起点开始。指定分支的 Turn 重试沿用原分支和幂等键。
- `archive_session` 和 `restore_session` 使用快照或上次状态变更回执中的会话版本。重试时沿用原请求 ID、幂等键和版本。
- `service_status` 返回最近验证的全量备份完成时间。对指定会话调用 `session_backup_status` 可获取已验证备份的事件游标、主库当前游标及可核实的未备份事件时间范围。维护状态下主库游标和时间范围均为空。
- `prepare_session_delete` 申请短期确认令牌。用户确认后，调用 `confirm_session_delete` 并传入原确认对象。SDK 保留原会话、版本和幂等命令，令牌不会出现在调试输出中。
- `prepare_session_export` 绑定原会话和命令取得短期挑战。用户确认后调用 `confirm_session_export`，再用 `download_session_export` 从当前服务的固定会话路由下载已发布的 ZIP。
- `list_plugins` 读取服务端已验签的安装清单和脱敏诊断。返回的 `configured` 表示服务端是否装配了安装目录，`verified` 项包含安装回执和 Manifest。
- 可信启动器使用 `prepare_backup` 获取短期确认凭据，取得用户确认后调用 `confirm_backup`。重试沿用同一个 `BackupConfirmation`，确认凭据绑定原服务端地址和请求标识。确认请求最多等待五分钟。
- `read_events` 读取一页持久事实；`subscribe_events` 将 SSE 和 WebSocket 的事件解码为同一结构。
- `get_message` 读取已提交的助手正文。消息标识可从完成事件的 `output_message_id` 或会话快照获取。
- `resume_events` 先读取快照。有可保留的本地投影时可传入其最近游标。返回 `reset_projection = true` 时，调用方先根据快照重置投影，再应用订阅事件。
- `approve_action` 保留响应版本和原审批绑定。当前服务器仍使用展开的绑定字段，并且只接受批准和拒绝。

CLI 优先使用受信任启动器传入的令牌。Windows 上未显式传入令牌时，CLI 从系统凭据库读取当前登录会话中与回环地址匹配的短期设备令牌。

Windows 服务启动时可通过 `--windows-client-credentials` 注册本机设备并自动续签。其他受信任启动器完成设备注册和令牌签发后，也可调用 `agent_local_credentials::save_device_token` 写入令牌与服务端到期时间，并在设备注销后调用 `clear_device_token`。其他平台目前使用启动器传入的环境变量。

## 终端命令

默认访问 `127.0.0.1:8765`。可通过 `CODEAGENT_ADDRESS` 设置其他回环地址，通过 `CODEAGENT_BEARER_TOKEN` 传入令牌。

```powershell
cargo run --offline -p agent-client-sdk -- server status
cargo run --offline -p agent-client-sdk -- plugin list
cargo run --offline -p agent-client-sdk -- backup create backup-request-01 backup-key-01
cargo run --offline -p agent-client-sdk -- session create request-01 key-01 workspace-local 'Example' config-default
cargo run --offline -p agent-client-sdk -- session branch create session-request-01 experiment --parent branch-session-request-01
cargo run --offline -p agent-client-sdk -- session backup session-request-01
cargo run --offline -p agent-client-sdk -- session export session-request-01 --output 'session-request-01.zip'
cargo run --offline -p agent-client-sdk -- session archive session-request-01 archive-01 archive-key-01 0
cargo run --offline -p agent-client-sdk -- session restore session-request-01 restore-01 restore-key-01 1
cargo run --offline -p agent-client-sdk -- session watch session-request-01 sse
cargo run --offline -p agent-client-sdk -- turn submit session-request-01 request-02 key-02 'Hello'
cargo run --offline -p agent-client-sdk -- turn submit session-request-01 request-03 key-03 'Try this' --branch experiment
cargo run --offline -p agent-client-sdk -- session message session-request-01 <消息标识>
```

手动全量备份要求可信启动器的管理凭据。按提示输入 `yes` 执行确认。遇到可重试错误时，可继续在同一进程输入 `yes`，沿用原确认凭据。标准输出只包含成功回执。

导出所属会话时，用 `--output` 指定新文件并按提示输入 `yes`。ZIP 下载验证完成后才写入所选目录，已有文件会保留。

完整命令列表可通过 `cargo run --offline -p agent-client-sdk -- --help` 查看。
