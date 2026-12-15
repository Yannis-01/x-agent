# 分叉会话的 created 标记与元数据继承：任务

## 1. 分叉标记

- [x] 1.1 Write tests：`tests/unit/codeagent/session/fork_origin/tests.rs` 覆盖 `ForkOrigin` 与
  `created` 参数袋的双向转换（`isFork` 必为 `true`、`forkMode` 缺失按 `Clone`、非分叉参数与空
  `parentSessionId` 不被判成分叉、`title` 仅在给出时出现）。
- [x] 1.2 Implement：新增 `src/codeagent/session/fork_origin.rs`（键名常量、`ForkOrigin`、
  `into_create_params` / `from_create_params`），`session/mod.rs` 声明 `pub mod fork_origin`。
- [x] 1.3 Implement：`src/codeagent/session/fork.rs` 用 `ForkOrigin::into_create_params` 组装
  `created` 参数，`custom_title` 非空时附带 `title`；模块文档补「created 参数」说明。
- [x] 1.4 Write tests：`tests/integration/codeagent_session_fork.rs` 的 `created` 参数断言补 `isFork` /
  `disablePersistence`，并覆盖自定义标题进入 `title` 参数、不落盘与子代理形态同样带标记；新增
  端到端用例 `a_fork_keeps_the_source_metadata_written_before_the_compact_boundary`（真实 JSONL 后端 +
  真实 `SessionMeta`）：先钉住 `full=false` 的拷贝确实丢掉压缩边界之前的元数据事实，再验证继承把它
  补回来且重开后仍能从新会话自己的转录重建。

## 2. session-meta 继承

- [x] 2.1 Write tests：新增 `tests/integration/codeagent_session_meta_fork.rs`（真实 `SessionMeta` + 内存转录后端）：
  分叉 `created` 补齐目标缺失的键；目标已有的键（含 `custom_title`）不被覆盖；继承值以
  `MetadataChanged` 事实进入目标转录并发布 `session/updated`；`pre` hook 拒绝只跳过该键；来源快照
  不可读时照常发布 `session-meta/create`；目标没有转录时首个 `Persist` 即停止；非分叉 `created` 不继承。
- [x] 2.2 Implement：`src/codeagent/session_meta/session_meta/mod.rs` 的 `on_session_created` 识别
  `ForkOrigin`，在 `session-meta/create` 之前调用 `inherit_fork`（实现放在
  `session_meta/session_meta/fork.rs`）。

## 3. 验证与收尾

- [x] 3.1 Verify：`cargo test -p codeagent-plugin-session-management` 全绿。
- [x] 3.2 Verify：`cargo fmt -p codeagent-plugin-session-management --check`、
  `cargo clippy -p codeagent-plugin-session-management --all-targets`、
  `cargo doc -p codeagent-plugin-session-management --no-deps` 无新增告警；
  `python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py` 通过。
- [x] 3.3 Review：对照 design §3 复核各 fork 场景的结论，清理本任务产生的临时产物。

## 4. 验证记录

- `cargo test -p codeagent-plugin-session-management`（rebase 到 `upstream/master` `5cae4d37e` 之后）：
  2037 passed / 0 failed（19 个测试目标，含新增的 6 个 `fork_origin` 单测、7 个 `codeagent_session_meta_fork`
  集成用例与 1 个端到端用例；上游已把集成测试合并为单个 `integration` 二进制，新增用例随之迁入
  `tests/integration/` 并在 `tests/integration.rs` 登记）。
- 端到端用例的反证：临时去掉 `on_session_created` 里的继承调用后，
  `a_fork_keeps_the_source_metadata_written_before_the_compact_boundary` 在「分叉出来的会话继承来源会话
  的标题」处失败（`left: None`），恢复后通过——压缩边界之前的元数据丢失是真实缺口，继承补上了它。
- `cargo fmt --check`：本次改动文件无差异；`codeagent_compact_reactive.rs` 与
  `support/session_meta_cwd.rs` 的导入顺序差异为既存，未纳入本变更。
- `cargo clippy --all-targets`：改动文件无新增告警；`fork.rs` 的 `fork_persisted` 参数过多（8/7）与
  `session/mod.rs` 的 `mod session` 同名告警为既存。
- `cargo doc --no-deps`：9 条既存告警，改动文件无新增。
- `python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py` 通过。
- 黑盒验证（本分支构建的 `codeagent.exe serve --config-dir <临时目录> --port 0`，真实模型，HTTP API）：
  新建会话 → `prompt_async` 发两条消息 → `PATCH /session/{id}` 写入自定义标题 → 以第一条 user 消息为锚点
  `POST /session/{id}/fork`。分叉会话只剩 1 条消息（截断生效），`title` 与 `metadata.custom_title` 等于锚点
  之后写入的标题（继承补回）；带 `customTitle` 的分叉保留请求里的标题（继承不覆盖）。临时配置目录（含
  设置文件副本）与日志在验证后删除。
