## 1. 创建与转录层

- [x] 1.1 Write tests for 创建路径：同 ID 且磁盘已有转录 → `InvalidInput("session already registered")`；`dispose_session_id` 切换场景不拒绝
- [x] 1.2 Implement `Session::create` 的 `session_exists` 前置判定（`codeagent/session/lifecycle.rs`）
- [x] 1.3 删除栅栏与 `create_transcripts` 的存在性语义**保持原样**：审计初稿两条缺口经既有回归用例复核后作废（删除栅栏不可逆是防复活设计；后端重复检查会造成反向依赖），见 design.md D4

## 2. 写路径闸门

- [x] 2.1 Write tests for `file_backup`：不存在的会话不建备份目录、不落库、不登记可逆变更；存在的会话行为不变
- [x] 2.2 Implement `record_completion` 的存在性闸门（`codeagent/file_backup/file_backup.rs`）
- [x] 2.3 Write tests for `session_meta` detached 写入：不存在的会话返回 `NotActive` 且不落 checkpoint 行（既有集成用例的夹具改为「已登记转录、未开门闩」）
- [x] 2.4 Implement detached 准入判据（`codeagent/session_meta/session_meta/write.rs` 的 `admission`）

## 3. 错误语义与事件顺序

- [x] 3.1 Implement `CompactionFailure::Failed` 的 `kind` 稳定分类字段与 `CompactError::SessionNotFound`（`codeagent/compact/compact.rs`、本地契约），HTTP 适配层与自动压缩改为按 `kind` 分类
- [x] 3.2 Implement `request_compaction` 把存在性确认提到事件发布之前
- [x] 3.3 Write tests for `compact_auto`：`SessionNotFound` 不计入熔断，其它失败照常计数
- [x] 3.4 Implement `compact_auto` 只为已存在会话建跟踪条目

## 4. 读路径与判据收敛

- [x] 4.1 Implement `session/display.rs::pre_compact_messages` 空记录后复核存在性
- [x] 4.2 Write tests for 展示视角：不存在的会话返回 `NotFound`，存在但空转录返回空列表
- [x] 4.3 Implement `WorktreeError::SessionNotFound` 与 `enter_worktree` / `exit_worktree` 的入口判定（不存在 → 404）
- [x] 4.4 Implement `session_media` 的 HTTP 端点前置 `session_exists`（存储层不引入会话依赖）

## 5. 验证与提交

- [x] 5.1 `cargo clippy -p codeagent-plugin-session-management -p context-management-contracts -p codeagent-plugin-subagent --all-targets`（改动文件零告警）
- [x] 5.2 `cargo test -p codeagent-plugin-session-management`：2132 通过 / 1 失败（`codeagent_session_worktree::worktree_hooks_override_git_create_and_remove`，在基线提交 `f025f3664` 上同样失败，沙箱限制临时目录必须在仓内导致 git 脏检查误判）
- [x] 5.3 `cargo check --workspace --all-targets --locked`
- [x] 5.4 `python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`、`openspec validate session-exists-wiring-quick --strict`
- [ ] 5.5 黑盒：启动 codeagent-core 验证会话创建、同 ID 重复创建、删除、压缩不存在的会话（本次以集成测试替代，沙箱内未起 Core）
- [x] 5.6 单个提交并创建 PR
