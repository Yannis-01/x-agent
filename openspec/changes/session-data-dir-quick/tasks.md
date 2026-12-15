# 任务：会话数据目录与三 cwd 模型

## 1. 契约仓（CodeAgentContracts PR #73）

- [x] 1.1 Write tests：纯声明改动，无实现逻辑；以 `cargo check` / `clippy` / `doc` / `rustfmt` 为验收。
- [x] 1.2 Implement：`session_project_dir` 语义收紧为"数据所在的项目目录"（字段名不变）；新增 `SessionApi::get_session_data_dir`（带缺省实现）；`change_cwd` 文档说明一并更新该字段。
- [x] 1.3 Update：`CHANGELOG.md` 的「待发布」记录语义收紧、新方法与合入顺序。
- [x] 1.4 Verify：`cargo check -p context-management-contracts --all-targets --locked`、`cargo doc -p context-management-contracts --no-deps --locked`、`rustfmt --edition 2024 --check` 对改动文件通过。

## 2. Core 仓（session-management）

- [x] 2.1 Write tests：生命周期单元测试（公式 / 跟随 `cd` / 只认 `session_project_dir` / `NotFound` / 工作区表待接入）、`codeagent_session.rs` 集成测试、`tests/plugin/session_data_dir.rs` 黑盒回环。
- [x] 2.2 Implement：`new_context` 与恢复路径填 `session_project_dir`；`change_cwd` 一并更新；`session_data_dir` 读该字段并返回绝对路径；`session.rs` 转发。
- [x] 2.3 Update：模块文档与测试断言按新语义调整；`agent-coordination` 测试替身保持字段名。
- [x] 2.4 Verify：`cargo check --workspace --all-targets` 通过；`--lib` 698 passed、`--test plugin` 85 passed、`--test integration codeagent_session::` 94 passed；`cargo clippy` 两个受影响 crate 无新增告警；`cargo doc --no-deps` 通过；`rustfmt --edition 2024 --check` 对改动文件通过；`check_test_layout.py`、`check_plugin_boundaries.py` 通过。（本地联调用 `[patch]` 指向同一基线 `b9e9ab0` 上的契约树并叠加 !73。）
- [ ] 2.5 收尾：移除 `[patch]` 与锁文件改动后提交并推送；Core 仓 PR 的 API 创建被 GitCode 的 pre-receive hook 拒绝（用已存在的 `session-workspace-cwd` 分支复现同样报错，说明是仓库侧 hook 而非本次改动），需在页面用 one-click 链接创建。

## 3. 跨仓

- [x] 3.1 契约基线与 Core 基线一致（`b9e9ab0` + 本次契约改动）；契约先合入、Core 随后刷锁的顺序写进 design.md。
- [ ] 3.2 契约 PR 合入后，Core 侧把锁文件刷到含改动的契约提交并复跑 2.4。
