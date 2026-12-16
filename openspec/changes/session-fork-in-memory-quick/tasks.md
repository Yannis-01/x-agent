# 会话只存在于内存：分叉与全部创建入口

## 1. 契约仓：不落盘分叉的开关

- [x] 1.1 `ForkOptions` 增加 `disable_persistence: bool`，`ForkOutcome.path` 改为 `Option<PathBuf>`，`SessionApi::fork_session` 文档写明不落盘语义（`full` 无效、`Branch` 拒绝）。
- [x] 1.2 `core-wire` 的 `SessionForkRequest` 增加可选 `disablePersistence`，随 `messageID` / `customTitle` / `full` 同形。
- [x] 1.3 `cargo fmt --check` + `cargo check -p context-management-contracts -p core-wire --all-targets` + `cargo test -p core-wire -p context-management-contracts` 通过。
- [x] 1.4 分支 `feat/fork-disable-persistence` 推到 gitcode 并创建 PR（!111）。

## 2. 本仓：不落盘分叉

- [x] 2.1 `lifecycle::replay_records`：把恢复路径的逐条重放抽成共用函数，`restored_entry` 改为调用它。
- [x] 2.2 `Session::register_in_memory`：登记无转录条目、绑定事件作用域、打开元数据门闩，不发事件。
- [x] 2.3 `fork_in_memory`：按锚点截断源视图、重放进消息日志、构造内存条目并登记；`Branch` 返回 `InvalidInput`。
- [x] 2.4 `fork_session_inner` 按 `disable_persistence` 分流（落盘流程拆到 `fork_persisted`、读源拆到 `read_fork_source`、标题拆到 `register_custom_title` 以控制函数长度）；`ForkOutcome.path` 在不落盘时为 `None`。
- [x] 2.5 更新 `fork.rs` 模块文档与 `execute_fork.rs` 的 TODO 描述（契约已具备开关，接线仍待办）。

## 3. 本仓：放开全部创建入口

- [x] 3.1 `POST /session`：`CreateBody` 接受 `disablePersistence`（缺省 `false`）并透传给 `CreateSessionParams.disable_persistence`。
- [x] 3.2 `POST /session/{id}/fork`：请求体 `disablePersistence` 映射到 `ForkOptions.disable_persistence`。
- [x] 3.3 旧端口 `SessionForkApi::fork_session` 增加 `disable_persistence` 参数，`ForkFacade` 透传。
- [x] 3.4 sidecar SDK 的 `create` / `session.fork` 接受 `disablePersistence`，`path` 按可空输出。

## 4. 测试与验证

- [x] 4.1 `codeagent_session_fork`：不落盘分叉不写转录/可读消息/关闭即消失、拒绝 branch、锚点截断、子代理形态随父关闭；`session_message_blackbox` 补 HTTP 端点用例（`disablePersistence` 走真实路由）。
- [x] 4.2 `rustfmt --check`、`cargo clippy -p codeagent-plugin-session-management -p codeagent-plugin-agent-coordination -p codeagent-plugin-session-controller --all-targets`（无新增告警）。
- [x] 4.3 `cargo test -p codeagent-plugin-session-management`、`cargo test -p codeagent-plugin-session-controller` 全量通过；`cargo check -p core-bootstrap --lib` 通过（`--all-targets` 受环境缺失的生成 SDK 阻断）。

## 5. 锁文件与收尾

- [x] 5.1 契约 PR !111 合入后（`CodeAgentContracts#f96074a`）刷新 `Cargo.lock`；本地联调的路径依赖已还原为 git 依赖。
- [x] 5.2 基到含 Core 迁移的新 master（`eddf0ed95`），复核构建与测试：session-management 1956 项、session-controller 100 项全绿，clippy 与 `core-bootstrap --lib` 通过；顺带补上迁移遗漏的 `display_delta` 测试字段。
- [ ] 5.3 持久化内容清理审查（临时脚本、联调路径、测试输出）。
