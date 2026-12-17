## Context

会话模型保存在 session-meta。个人偏好和配置文件用于初始化，不能覆盖已保存的会话选择。

## Goals / Non-Goals

支持 V2 显式记住模型，为所有客户端统一选模语义。此次不调整 TUI、会话域、V1 或推理请求协议。

## Decisions

- PATCH /api/v2/session/{sessionID} 单独提交结构化 model 表示主动选模。通过鉴权的本机持久会话同步默认值。临时会话保留内存选择。省略 model 不切模，显式 null 仅恢复会话默认。旧客户端提交 model 对象时也会触发新行为。
- POST /api/v2/session 只初始化会话。在创建前已确认选择的客户端，可在创建成功后用同一模型再发一次 PATCH。
- 模型域在会话提交完成后串行同步默认值，校验该会话当前选择。只对用户和会话绑定项目本地配置合并顶层 provider、model。保留共享配置与凭据。发布最新配置快照，下一次推理按既有规则读取会话选择。
- model-selection 依据选模来源和会话是否持久化决定同步范围。会话控制器只转换协议、鉴权及返回结果，bootstrap 只装配服务并从可信会话绑定解析项目根。
- model-custom 通过 ConfigSchemaRegistry 注册 provider、model 两个私有字段，用同一次 SettingsMutation 提交一对字段。用户层走 write_user，项目层绑定工作区后走 apply_mutation(Local)。通用配置服务负责并发保护、文件提交与变更通知，模型域在写入后刷新相应快照。
- 新会话显式值优先，其后为有效项目选择、个人偏好、用户配置、部署及目录回退。已建会话的切换沿用 session-meta 提交通知。重复选择可以修复未同步的偏好。

## Risks / Trade-offs

会话、个人偏好和文件没有跨存储事务。仅显式请求的响应 metadata.model_sync 返回 preference、user、project 三个布尔值，false 表示未同步或无适用目标。会话已提交时不回滚，允许用户重新确认。无注册工作区时绝不回退到进程目录。
