## 1. 契约：转录与会话端口新增存在性检查

文件与依据见 design.md 的 D1。契约在 CodeAgentContracts，Core 跟随其默认分支。

- [x] 1.1 Write tests for 两个缺省实现（CodeAgentContracts `crates/context-management-contracts/tests/session_exists.rs`）：一律返回「不支持」
- [x] 1.2 Implement `TranscriptApi::session_exists` 与 `SessionApi::session_exists` 的接口声明、返回「不支持」的缺省实现与文档，提交到 CodeAgentContracts 并创建 PR（!152）
- [x] 1.3 契约合入默认分支后，在 Core 执行 `cargo update -p core-contracts` 把 `Cargo.lock` 刷新到 2120e05（含 !153、!154）；为通过 !153 删除的字段，去掉 3 处 `inheritance_tree: None` 残留引用（`bootstrap-agent-kernel` 1 处，`tool-runtime`、`execution-plans` 测试各 1 处，与 !661 重叠）

## 2. 恢复兼容插槽

文件与依据见 design.md 的 D3 与「文件结构」。

- [x] 2.1 Write tests for 插槽注册、路由导入、断点续传、空翻译、列表合并、删除不导入：找回 36165578f 的 `tests/integration/codeagent_transcript_compat.rs` 并在 `tests/integration.rs` 声明
- [x] 2.2 Implement 插槽注册表与列表合并、导入与断点续传：新增 `transcript/compat.rs`
- [x] 2.3 Implement `Transcript` 的插槽字段与路由接线：`backend_for` / `fallback_backend` / `existing_backend`，`register_store` 与 `unregister_store` 改用共用注册表函数，新增 `register_compat_store` / `unregister_compat_store`
- [x] 2.4 Implement 删除不触发导入

## 3. 存在性检查

文件与依据见 design.md 的 D2、D4、D5。

- [x] 3.1 Write tests for 转录层存在性检查：待落盘、插槽会话导入、无人持有、导入失败、定位不导入
- [x] 3.2 Implement `Transcript::exists` 与 `TranscriptApi::session_exists`（`held_by_backend` 显式探测主后端，不触发导入的定位改用 `existing_backend`）
- [x] 3.3 Write tests for 会话层存在性检查：已登记、未登记且只在插槽、不存在；关闭后只有落过盘的会话仍存在；JSONL 后端重启后按真实落盘判定
- [x] 3.4 Implement `Session::session_exists`（`session/queries.rs`）与 `session.rs` 的转发表

## 4. 验证与提交

- [x] 4.1 Verify：`cargo test -p codeagent-plugin-session-management`、`cargo check --workspace --all-targets --locked`、`cargo fmt --check`、`cargo clippy -p codeagent-plugin-session-management --all-targets`、`cargo doc -p codeagent-plugin-session-management --no-deps`、`python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`
- [x] 4.2 黑盒验证：启动 codeagent-core，确认启动日志无插槽注册冲突，会话创建、恢复、列表行为不变
- [x] 4.3 整理提交：rebase 到最新 master（master 已由 dece95743 找回 `compat.rs` 与原集成测试文件，但 `Transcript` 未接线，本变更补上接线），单个提交，标题 `[Feature] 转录与会话提供存在性检查并恢复兼容插槽`
- [x] 4.4 推送分支并创建 Core PR（!687），PR 描述按 `.gitcode/PULL_REQUEST_TEMPLATE.md` 填写

## 5. 导入后交接旧数据

文件与依据见 design.md 的 D7。契约在 CodeAgentContracts（!160），Core 跟随其默认分支。

- [x] 5.1 Write tests for 交接目录、随 `cd` 迁移、随删除清理、内存后端跳过、交接失败不影响导入、主后端删除后不再存在：新增 `tests/integration/codeagent_transcript_compat_handover.rs`，假插槽抽到 `tests/support/compat_slot.rs`
- [x] 5.2 Implement 契约方法 `TranscriptCompatibleBackend::handover_transcript` 与 `delete_transcript` 的缺省实现（分别返回「不搬运」「未清除」）并创建契约 PR（CodeAgentContracts !160）
- [x] 5.3 Implement `Transcript::handover`（导入成功后准备 `compat` 目录并调用插槽）、删除后清除选型登记
- [x] 5.4 Write tests for 删除只在插槽里的会话：插槽清除旧数据后不残留且不导入、清除失败时本进程内仍隐藏
- [x] 5.5 Implement `Transcript::delete_legacy_from_compat`，删除时插槽仍持有会话则先让它清除旧数据
- [x] 5.7 去掉进程内的「已删除」标记（`dismissed`）：插槽清不掉旧数据时删除直接报错，主后端上的转录保持原样；同步调整删除相关用例
- [x] 5.6 契约 !160 合入默认分支（77b3760）后，rebase 到最新 master 并执行 `cargo update -p core-contracts` 刷新 `Cargo.lock`（cc84067 → 77b3760），推送并更新 Core PR（!687）；master 已自行完成 !153 的适配，本变更不再包含那 3 处 `inheritance_tree: None` 的删除
