## 1. 契约仓

- [x] 1.1 `SessionContext` 新增 `session_cwd` 字段并更新 `change_cwd` / `get_create_cwd` 文档
- [x] 1.2 `cargo check -p context-management-contracts --all-targets` 通过
- [x] 1.3 推分支并创建契约仓 PR：<https://gitcode.com/rit-cac/AgentContracts/merge_requests/165>

## 2. 会话侧（真实工作目录）

- [x] 2.1 Write tests：`change_cwd` 改真实目录、`change_worktree_cwd` 不改、恢复按 cwd 事实取真实目录
- [x] 2.2 Implement `lifecycle`：`new_context` / `restored_context` / `change_cwd` 维护 `session_cwd`
- [x] 2.3 Implement `registry`：新增 `scope_cwd`（真实目录优先，旧数据回退当前目录）
- [x] 2.4 Implement `lifecycle`：三处 `bind_scope` 改用 `scope_cwd`

## 3. `cd` 后改绑作用域

- [x] 3.1 Write tests：`cd` 成功后改绑一次、幂等/未受信任/迁移失败/写入回滚都不改绑
- [x] 3.2 Implement 业务层：`CwdScopeSwitch` 端口 + `cd` 成功后、发事件前调用
- [x] 3.3 Implement 适配层：可选 `EventScopesService`，加载绑定取代次 → 释放 → 同代次绑定新目录，
      失败回退原工作区并记 warn
- [x] 3.4 测试替身 `RecordingScope` 与 `business_with_scope` 装配

## 4. 验证

- [x] 4.1 `cargo test -p codeagent-plugin-session-management --lib`（session / session_meta_cwd 全绿）
- [x] 4.2 `cargo check --workspace --all-targets`（除既有缺失的 SDK 生成文件外无新增错误）
- [x] 4.3 `cargo fmt --check` / `cargo clippy`（本 crate）
- [x] 4.4 契约仓 MR !165 合入后刷新 `Cargo.lock` 并移除本地 path patch：先按 old 基线锁定到合入提交
  `359d001`，随后 rebase 到最新主线（`440ef940`）并改为默认分支提交 `77281cd`（主线已接入对应
  契约线，`core-bootstrap` / `agent-runtime` 编译通过）
- [x] 4.5 Core PR：<https://gitcode.com/rit-cac/CodeAgentCore/merge_requests/707>
- [x] 4.6 黑盒（真实 Core + HTTP/SSE + 本地 mock 模型）：A 目录创建会话并订阅 `/api/v2/event?directory=A`，
      第一轮 prompt 收到 20 条会话事件；`POST /session/{id}/cd` 切到 B 后新建 `directory=B` 订阅，
      第二轮 prompt 收到 19 条会话事件，且 A 订阅计数不再增长（作用域已改绑到 B）
