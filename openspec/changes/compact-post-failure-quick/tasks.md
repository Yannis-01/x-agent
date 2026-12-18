# 压缩在引擎阶段失败时也发布 post/compact 任务

路径相对 `crates/core/plugins/context-management/session-management/`，契约文件另注明。

## 1. 契约

- [x] 1.1 `PostCompactPayload` 新增 `failure: Option<CompactError>` 字段，文档说明失败载荷的含义
   （空壳候选、空摘要）。
   文件: `crates/core/contracts/context-management-contracts/src/session_management/compact/compact/events.rs`

## 2. 测试

- [x] 2.1 写测试：新增 `tests/integration/codeagent_compact/post_failure.rs`，覆盖
   `specs/compact-post-failure/spec.md` 的 7 个场景，期望值按 design 的 Test Design 锁定；在
   `tests/integration/codeagent_compact.rs` 里登记该子模块。
   文件: `tests/integration/codeagent_compact.rs`、`tests/integration/codeagent_compact/post_failure.rs`

## 3. 实现

- [x] 3.1 实现：`candidate()` 拆成 `pre_candidate` 与 `engine_candidate`；引擎阶段出错时发布带
   `failure` 的 `post/compact` 后返回原错误，成功载荷的 `failure` 为 `None`；载荷构造与失败发布
   放在新文件 `post_compact.rs`。
   文件: `src/codeagent/compact/compact.rs`、`src/codeagent/compact/compact/post_compact.rs`

## 4. 验证

- [x] 4.1 `openspec validate compact-post-failure-quick --strict`。通过。
- [x] 4.2 rustfmt、clippy、`session-management` 与 `context-management-contracts` 的测试、测试布局
   与插件边界脚本。结果：改动文件 rustfmt 检查通过（`cargo fmt --all` 在本机因路径过长报
   os error 206，改为按包格式化，格式化带出的 5 个无关文件已还原）；clippy 在改动文件上无告警，
   未改动文件存在基线即有的告警（`session-management` 库 32 处、单元测试入口 3 处，
   `context-management-contracts` 的 `transcript_ext` 测试 1 处未使用导入）；
   `session-management` 2149 通过、1 失败（`codeagent_session_worktree::worktree_hooks_override_git_create_and_remove`，
   基线同样失败）；`context-management-contracts` 26 通过；布局与插件边界脚本通过。
- [x] 4.3 `cargo check --workspace --all-targets --locked`，核对新增字段的构造处均已补值。
   结果：全仓检查在基线即被 `clients/agent-client-sdk/rust/src/gen/mod.rs` 缺失阻断；改为核对
   `post/compact` 的两个订阅方 `hook-management`、`ecosystem-compatibility` 的库目标，均编译通过。
   本会话的沙箱拒绝测试进程在工作区之外建临时目录，测试需把 `TMP`/`TEMP` 指到工作区内运行。
