# Bootstrap `ServerState` 字段归属

本文对应 `crates/core/bootstrap/src/models.rs` 中的 `ServerState`，按字段写明写入者、读者、
资源所有者以及仍由组合根持有的理由。公开装配入口 `AssemblyRequest`、`HostAssembly` 与
`RunningCore` 不暴露本结构；独立宿主通过 `HostRoutes<S>` 自选状态类型。

## 字段清单

| 字段 | 写入者 | 主要读者 | 资源所有者与释放 | 组合根持有理由 | 后续归属 |
| --- | --- | --- | --- | --- | --- |
| `app` | 启动装配绑定 `AppService` | Turn 接纳、会话与事件路由 | Cordis 代次；宿主退役时逆序卸载 | 兼容字段，独立路由与嵌入宿主直接读取协调器 | 会话管理插件端口 |
| `managed_app` | 托管启动绑定 | 托管会话接纳 | 同上 | 区分托管与独立装配的协调器副本 | 会话管理插件端口 |
| `auth_token` | 启动凭据装配 | 边缘访问中间件、模型供应商读取检查 | 启动快照；随进程释放 | 边缘身份配置，组合根是唯一可信来源 | 边缘身份服务 |
| `devices` | 启动凭据装配 | 访问中间件、设备令牌校验 | 启动快照 | 同上，启动器与设备凭据必须同源 | 边缘身份服务 |
| `host` | 宿主启动与常驻身份绑定 | 活动监控、进度、恢复、设备注销与交接 | 同一轮启动共享进度缓存、任务计数、恢复日志和常驻设备凭据轮换回调 | 插件重载后仍须沿用同一实例身份 | 宿主生命周期服务 |
| `storage` | 启动存储装配 | Turn、事件、备份、恢复 | 实例锁随 `LocalService` 释放 | 主库句柄需要与监听、锁同寿命，业务侧只收窄为端口 | 存储插件端口 |
| `runtime_approval` | 审批服务装配 | Turn 执行与审批路由 | 审批插件代次 | 续期队列需要与调度器同一把检查点密钥 | 审批插件 |
| `tool_runtime` | 工具运行时装配 | 工具调用与事件投影 | 工具运行时代次 | 工具句柄与子进程池同寿命 | 工具运行时插件 |
| `capability_gateway` | 策略装配 | 能力评估与高风险调用 | 共享状态，随最后引用释放 | 评估与执行必须共享同一份策略绑定 | 安全检查插件 |
| `policy` | 策略装配 | 能力评估 | 同上 | 策略版本与规则集的发布点 | 安全检查插件 |
| `reapprovals` | 审批装配 | 续期路由与调度器 | 审批插件代次 | 续期发现需要签名密钥，密钥由启动器注入 | 审批插件 |
| `transients` | 事件传输装配 | SSE 与 WebSocket 订阅 | 事件传输代次 | 瞬态事件随传输代次退役 | 事件传输插件 |
| `lifecycle_context` | 启动装配 | 生命周期事件、模型与工作区查找 | Cordis 根上下文 | 组合根是唯一持有根上下文的位置 | 各领域服务端口 |
| `model_credentials` | 模型凭据装配 | 模型路由与凭据轮换 | 凭据代次 | 凭据发布点需要与模型目录同寿命 | 模型管理插件 |
| `admission_provider` | 启动接纳装配 | Turn 接纳与配额 | 接纳代次 | 接纳判定与调度器共享同一配额 | 会话管理插件 |
| `model_catalog` | 模型目录装配 | 目录读取与调度 | 模型目录代次 | 目录句柄由组合根发布给插件读取 | 模型管理插件 |
| `desktop_install_bin` | 启动探测 | 桌面目录授权 | 启动快照 | 安装路径只在启动时可知，授权快照由组合根分发 | 模型目录授权端口 |

## 已迁出的状态

以下状态已不在此结构中，记录替代位置以便回归时核对：

| 原字段 | 替代实现 | 回归入口 |
| --- | --- | --- |
| `maintenance_dispatch` | 调度器启动参数 `SchedulerInput` | `server_lifecycle` |
| `tool_assembly`、`skill_command_assembly`、`subprocess_host` | 运行时装配资源 `RuntimeMounts` | `host_assembly`、`server_lifecycle` |
| 模型目录读取与授权回调 | `ModelCatalogReader`、`ModelScopeInputs` | `model_catalog` |
| 供应商读取权限回调 | 启动器与设备凭据的弱引用 | `model_catalog` |

## 公开入口

`AssemblyRequest::with_assembly` 只接受插件计划与替换槽；`AssemblyContext` 提供类型化
`get`、挂载与数据目录，不提供 `state()` 访问器。新增业务状态应先落到所属插件的 Service，
再由组合根在启动时注入，避免重新扩张本结构。
