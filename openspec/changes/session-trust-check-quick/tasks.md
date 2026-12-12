## 1. 信任端口与 `cd`

- [x] 1.1 Write tests for `cd`：未受信任且未声明 → `NotTrusted` 且无副作用；未受信任但声明 `trust=true` → 成功且 `trusted=false`；已受信任 → 成功且 `trusted=true`；查询失败与端口缺席 → `NotTrusted`
- [x] 1.2 Implement `codeagent/workspace_trust`：`DirectoryTrust` 业务端口、`TrustUnavailable`、`directory_trusted`（失败关闭），以及 `impl DirectoryTrust for WorkspaceService`（只转发 `is_trusted`）
- [x] 1.3 Implement `cd`：目录校验后判定信任，`trust` 入参生效，`trusted` 回填真实结论，清理 `TODO(trust-check)` 与模块文档
- [x] 1.4 Implement `SessionMetaCwdPlugin`：配置携带可选端口并在 `apply` 注入

## 2. 状态栏命令

- [x] 2.1 Write tests for statusline：未受信任不执行子进程且响应为 `{"succeeded": false}`；受信任时命令执行一次并返回输出
- [x] 2.2 Implement statusline：读到配置后、启动子进程前判定信任，未受信任返回未执行并记 warn
- [x] 2.3 Implement `SessionStatuslinePlugin`：配置携带可选端口并在 `apply` 注入；清理 `TODO(session-statusline)` 中该项

## 3. 宿主装配与文档

- [x] 3.1 Implement 装配：两个插件 `inject` 声明 `optional::<WorkspaceService>()`，`apply` 把服务快照适配成端口；`session-management` 新增对 `codeagent-plugin-workspace-management` 的依赖。`bootstrap` 不改
- [x] 3.2 Implement contracts 文档：更新 `session-meta-cwd` 的 `api.rs` / `types.rs` 注释口径（不加字段、不改端点）
- [x] 3.3 验证：`cargo fmt`、`cargo check --workspace --all-targets --locked`、相关 crate 测试、`cargo clippy --all-targets -- -D warnings`、布局与边界脚本
- [x] 3.4 黑盒验证：起真实服务走 HTTP 断言 `cd` 的 403/放行与状态栏命令的未执行/执行
