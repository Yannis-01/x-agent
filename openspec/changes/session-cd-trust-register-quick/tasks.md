## 1. 契约与信任端口

- [x] 1.1 `context-management-contracts`：`SessionMetaCwdApi::set_cwd` 的 `trust` 改为 `Option<bool>`，更新 `CwdChange::trusted` 与 `CwdError::NotTrusted` 注释口径。
- [x] 1.2 `workspace_trust.rs`：`DirectoryTrust` 增加 `trust_directory` 并在 `WorkspaceService` 上转发 `set_trust(directory, true)`；新增 `trust_directory` 辅助函数。
- [x] 1.3 `session_meta_cwd.rs`：`resolve_target_trust` 实现 `Some(true)` 登记、`Some(false)` 拒绝、`None` 不拦截与 `trusted` 口径。

## 2. 端点与装配

- [x] 2.1 `session-controller`：`cd` 传递 `Option<bool>`，403 错误码改为 `workspace.not_trusted`。
- [x] 2.2 更新 `FakeCwd`、`NoCwd` 与现有测试调用签名。

## 3. 测试与验证

- [x] 3.1 单元测试覆盖：显式 false 拒绝无副作用；缺省放行且 `trusted=false` 不写信任；`trust=true` 登记信任且 `trusted=true`；已受信任目录不重复写；查询失败与端口缺席行为。
- [x] 3.2 插件测试覆盖：真实 `WorkspaceService` 下 `trust=true` 写入全局信任且响应 `trusted=true`；信任来源缺席时缺省放行且 `trusted=false`。
- [x] 3.3 会话控制器测试覆盖：缺省 `trust` 不拦截、`trust=true` 返回 `trusted=true`、显式 false 返回 403 且错误码 `workspace.not_trusted`。
- [x] 3.4 验证：`cargo fmt`、`cargo test` 相关 crate、`cargo check`（改动 crate）、`cargo clippy`、静态门禁脚本、`openspec validate session-cd-trust-register-quick --strict`。
- [x] 3.5 真实 HTTP 黑盒：`session_cd_trust_blackbox::session_cd_trust_semantics_over_loopback_http` 用真实 `LocalService` + 回环 HTTP + 隔离配置目录验证 `trust=true` 登记并 `trusted=true`、显式 `trust=false` 返回 403 `workspace.not_trusted`、缺省 `trust` 放行且不写信任。
