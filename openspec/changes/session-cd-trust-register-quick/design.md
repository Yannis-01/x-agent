# `cd` 信任声明语义修复设计

状态：按设计系统规格对齐 3.2 基线行为。

## 依据

- `system_spec/内核/上下文/会话/系统设计-内核-上下文-会话-会话数据管理.md`：
  - `trust` 可选；仅 `trust=false` 且目标目录未信任时拦截 403；`trust=true` 保存信任到全局配置并继续；缺省（undefined）不拦截。
  - `trusted` 表示新目录是否已信任。
- `system_spec/内核/服务与编排/系统设计-内核-服务与编排-接口全量表-v2-对内.md`：`session.cd` 触碰数据结构含 `信任状态 saveGlobalConfig`，403 错误码为 `workspace.not_trusted`。

## 决策

### D1 `Option<bool>` 区分三种声明

`SessionMetaCwdApi::set_cwd(..., trust: Option<bool>)` 保留原始请求的缺省信息；`session-controller` 不再 `unwrap_or(false)`。

### D2 信任登记复用 `WorkspaceService::set_trust`

`DirectoryTrust` 增加 `trust_directory`，生产实现直接转发 `WorkspaceService::set_trust(directory, true)`，不重复实现 `~/.cac.json` 写入。业务层在 `set_cwd_locked` 的目录校验之后、幂等判定与任何副作用之前调用 `resolve_target_trust`：

- 已有信任：`trusted = true`，不再写（`set_trust` 本身也幂等）。
- `Some(true)` 且未信任：调用登记；成功则 `trusted = true`；登记失败记 warn 并保持 `trusted = false`，仍按显式声明放行。
- `Some(false)` 且未信任：返回 `CwdError::NotTrusted`，不 flush/迁移/改目录/写元数据/发事件。
- `None`：不拦截也不写，`trusted` 取查询结果；查询失败或端口缺席按未受信任处理。

### D3 错误码对齐

`CwdError::NotTrusted` 的 HTTP 403 错误码改为设计接口表记录的 `workspace.not_trusted`。响应 `strict` 字段形状不变。

### D4 不改动

- 转录迁移、session-meta 写入、作用域改绑与事件链路。
- 状态栏只读信任判定。
- 外部 `CodeAgentContracts` 仓与 wire DTO 类型；不改 `bootstrap` 生产代码。
