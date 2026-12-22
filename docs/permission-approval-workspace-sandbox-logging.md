# 权限、审批、工作区与沙箱插件的诊断日志

本文说明这四个插件怎样写日志、日志落在哪里，以及每个模块记录哪些事件。写法与仓库现有模块一致，依据 `docs/logging-best-practices.md`。

## 1. 结论

- 插件用 `tracing` 写日志，每个插件一个固定的 target。target 同时用来标识是哪个模块打的日志。
- 输出由宿主 `crates/core/bootstrap-runtime/src/observability.rs` 决定。插件不写文件路径，也不自己管理输出。
- 每个插件的 target 必须登记在 `is_local_diagnostic` 的白名单里。没登记的 target 不报错，日志直接丢弃。
- 不使用 Cordis 的 `ctx.logger()`。框架的日志对象只提供到导出器为止，仓库里没有任何导出器，写进去的内容不会落盘。

## 2. 日志落在哪里

| 启动方式 | Core 统一文件 | CLI 标准错误 |
|---|---|---|
| SDK 以终端模式启动 | 服务数据目录下的 `logs/core.log.<UTC 日期>` | 不镜像 tracing 诊断 |
| 其他方式 | 启动工作目录下的 `logs/core.log.<UTC 日期>` | 保留原诊断输出 |

文件保留这四个插件的 INFO 及以上诊断（权限、审批此前进入 Runtime 文件的 DEBUG 诊断也保留）；详见 [Core 统一日志](logging-best-practices.md#core-统一日志)。CLI stderr 的级别规则不变：被 SDK 启动器拉起且没有设置 `CODEAGENT3_DEFAULT_DEBUG` 时只输出 WARN 及以上，其他情况输出 INFO 及以上。

## 3. 级别

| 级别 | 用于 |
|---|---|
| INFO | 值得注意的业务节点：权限判定结果、模式切换、规则变化、审批创建与回复、信任变更、对账完成 |
| WARN | 正常运行中的意外，系统已经降级或推迟处理：工作进程断开、对账中途停止 |
| ERROR | 不该发生、需要有人修的状态：配置读取失败导致规则被清空、保存的模式不可用而回退、事件发布失败、长期授权写入失败、维护任务失败 |

关于 INFO 的一点说明：日志规范要求成功路径最多记到 DEBUG。这里的权限判定、审批创建等属于成功路径，按默认配置 DEBUG 不会输出，联调时看不到。为了能定位问题，这些事件记为 INFO，并且只记关键节点，不逐个接口、逐条规则地记。

## 4. 记录什么

- 正文是固定的事件名，变化的值放进属性。
- 可以记录：`session_id`、`turn_id`、`call_id`、`request_id`、工具名、权限模式、结论、结论来源、规则类别、修订号、各类故障类别。
- 不能记录：工具参数、文件路径、规则原文、命令内容、审批的展示内容、提示词、模型响应、错误原文。需要区分对象时用标识，不用内容。

## 5. 权限插件

target：`codeagent_permission`。

| 事件 | 级别 | 属性 | 触发位置 |
|---|---|---|---|
| `permission_evaluation_triggered` | INFO | `event`、`session_id`、`turn_id`、`call_id`、`tool_name` | 收到 `tool.execute.before` 时 |
| `permission_decided` | INFO | 同上，另加 `decision`、`mode_id`、`decided_by`、`rule_vote` | 判定结束时 |
| `permission_evaluation_failed` | ERROR | 同上，另加 `error.type` | 判定失败时 |
| `permission_mode_changed` | INFO | `session_id`、`mode_id`、`revision` | 模式切换提交后 |
| `permission_rules_updated` | INFO | `session_id`、`revision`、`rule_count` | 规则增删后 |
| `working_directories_updated` | INFO | `session_id` | 额外工作目录增删后 |
| `permission_settings_read_failed_rules_cleared` | ERROR | `scope` | 读取配置失败，规则按空配置处理 |
| `permission_rules_initial_load_failed` | ERROR | 无 | 启动时默认目录的规则加载失败 |
| `permission_mode_unavailable_fell_back_to_default` | ERROR | `session_id`、`mode_id` | 保存的模式不可用，回退到 default |
| `permission_rules_reload_failed` | ERROR | 无 | 配置变更后的规则刷新失败 |
| `permission_session_modes_cleanup_failed` | ERROR | `session_id` | 会话关闭后权限模式记录清理失败 |
| `permission_session_rules_cleanup_failed` | ERROR | `session_id` | 会话关闭后会话规则清理失败 |
| `permission_event_publish_failed` | ERROR | `event`、`error.type` | 事件派发被拒绝或监听器失败 |
| `permission_config_fields_registration_failed` | ERROR | 无 | 配置项登记失败 |

`decided_by` 的取值是 `system_whitelist`、`rules`、`mode`、`path_safety`，表示结论由四层中的哪一层给出。

## 6. 审批插件

target：`codeagent_approval`。

| 事件 | 级别 | 属性 | 触发位置 |
|---|---|---|---|
| `approval_ask_triggered` | INFO | `event`、`session_id`、`turn_id`、`call_id`、`tool_name` | 收到 `tool.execute.ask` 时 |
| `approval_fact` | INFO | `event`、`request_id`、`session_id`、`call_id`、`state`、`reply`、`downgraded`、`effect_state` | 审批事实提交后 |
| `approval_ask_unavailable` | ERROR | `session_id`、`call_id`、`request_id`、`error.type` | 创建审批或等待结果失败 |
| `approval_always_allow_effect_failed` | ERROR | `request_id`、`handler_id`、`error.type` | 长期授权未能写入 |
| `approval_maintenance_failed` | ERROR | 无 | 定时维护任务失败 |
| `approval_maintenance_effect_prepare_failed` | ERROR | `request_id`、`handler_id`、`error.type` | 维护任务准备长期效果失败 |
| `approval_maintenance_effect_start_failed` | ERROR | `request_id`、`error.type` | 维护任务启动长期效果失败 |
| `approval_reply_effect_prepare_failed` | ERROR | `request_id`、`handler_id`、`error.type` | 用户回复后准备长期效果失败 |
| `approval_reply_effect_start_failed` | ERROR | `request_id`、`error.type` | 用户回复后启动长期效果失败 |
| `approval_event_publish_failed` | ERROR | `event`、`error.type` | 事件派发被拒绝或监听器失败 |
| `approval_config_fields_registration_failed` | ERROR | 无 | 配置项登记失败 |

`approval_fact` 的 `event` 属性取 `approval_asked`、`approval_resolved`、`approval_effect_resolved`，分别对应创建、用户回复或超时取消、长期授权结束。超时和取消都通过 `approval_resolved` 体现，看 `state` 属性区分。

## 7. 工作区插件

target：`codeagent_workspace_management`。

| 事件 | 级别 | 属性 | 触发位置 |
|---|---|---|---|
| `workspace_reconciliation_completed` | INFO | `attached`、`detached` | 启动对账完成 |
| `workspace_registered` | INFO | `workspace_id` | Workspace 登记完成 |
| `workspace_deleted` | INFO | `workspace_id` | Workspace 删除完成 |
| `workspace_reconciliation_stopped` | WARN | `error` | 对账中途无法继续 |
| `workspace_trust_changed` | INFO | `scope`、`trusted`；按 Workspace 变化时另加 `workspace_id` | 信任状态设置成功 |
| `session_association_failed` | WARN | `error`、`event` | 建立会话关联失败 |
| `session_dissociation_failed` | WARN | `error`、`event` | 移除会话关联失败 |
| `find_files_skipped_entries` | DEBUG | `skipped` | 文件名检索跳过了无法读取的条目 |

这个插件原本就有三条日志，但 target 没有登记，一直没有输出。登记后三条都可以输出；最后一条是 DEBUG，按默认级别不输出。

## 8. 沙箱插件

target：`codeagent_sandbox`。

| 事件 | 级别 | 属性 | 触发位置 |
|---|---|---|---|
| `sandbox_worker_launch_accepted` | INFO | `plugin_id` | 隔离 Worker 启动流程被接纳，路由候选已创建 |
| `sandbox_worker_launch_failed` | ERROR | `error_type` | 隔离 Worker 启动流程失败 |
| `sandbox_worker_startup_ready` | INFO | 无 | Worker 启动收束为 Ready |
| `sandbox_worker_startup_not_ready` | WARN | 无 | Worker 启动收束为非 Ready |
| `sandbox_workers_stopped` | INFO | `stopped` | 宿主停止阶段全部 Worker 收束完成 |
| `sandbox_worker_stop_failed` | ERROR | `error_type` | 单个 Worker 停止收束失败 |
| `sandbox_worker_transport_failed` | WARN | `fault_code` | 与工作进程的调用超时、回执无效或传输不可用 |
| `sandbox_worker_exited_before_stop` | WARN | 无 | 工作进程在收到停止请求前退出 |
| `sandbox_worker_invocation_disconnected` | WARN | 无 | 工作进程的调用通道断开 |

工作进程的路径、启动参数和错误原文不记录。

## 9. 事件入口的记录方式

以事件作为调用入口的两个地方各记一条，带上能区分会话和请求的标识：

- 权限插件收到 `tool.execute.before`：记 `permission_evaluation_triggered`，带会话 ID、Turn ID、调用 ID 和工具名。
- 审批插件收到 `tool.execute.ask`：记 `approval_ask_triggered`，带会话 ID、Turn ID、调用 ID 和工具名。

同一次工具调用在两个插件里用同一个 `call_id`，可以据此把权限判定和审批串起来。事件的入参只取这些标识，工具参数不进日志。

## 10. 事件发布失败

四个插件发布通知事件时，派发被拒绝或监听器失败都记一条 ERROR，`error.type` 区分 `dispatch_rejected` 和 `listener_failed`。监听器失败可能来自其他插件，本插件修不了，但用户选择了长期授权而规则没有写入时，自己不会察觉，所以仍按 ERROR 记录。

## 11. 没有做的事

- 没有建立操作记录，也没有接入审计。按设计，权限和审批的结果最终应由审计记录承载，审计的格式和存放方式尚未确定。
- 没有给这四个插件单独增加日志文件，日志与宿主诊断共用输出。
- 沙箱的 WASM 主机启动与调用结果暂未记录，后续需要时按同样的方式补充。
