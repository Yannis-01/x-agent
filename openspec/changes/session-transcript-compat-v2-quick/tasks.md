## 1. 契约：翻译只返回成功/失败并支持兼容子会话列表

文件与依据见 design.md 的 D1。契约在 CodeAgentContracts，Core 跟随其默认分支。

- [x] 1.1 Write tests for 最小插槽的新签名与 `list_sub_transcripts` 缺省为空：更新 CodeAgentContracts `crates/context-management-contracts/tests/compat_legacy_data.rs`
- [x] 1.2 Implement `transcript_translate` 返回 `Result<(), TranscriptError>`、新增 `list_sub_transcripts` 缺省实现、移除 `TranslatedTranscript` 并更新文档
- [x] 1.3 提交契约改动、推送分支并创建契约 PR（CodeAgentContracts !175）；Core `Cargo.lock` 固定到契约提交 `f96077c`（PR 合入默认分支后刷新到合入后提交）

## 2. Core 兼容插槽导入改为加载插槽生成的 v2 会话

文件与依据见 design.md 的 D2、D4。

- [x] 2.1 Write tests for 插槽自产会话的正常加载、无输出拒绝、翻译失败重试与存在性检查：更新 `tests/support/compat_slot.rs` 与 `tests/integration/codeagent_transcript_compat.rs`
- [x] 2.2 Implement `Transcript` 与 `compat.rs` 的翻译调用、重新定位加载、选型登记与交接，删除重放/导入未完成逻辑
- [x] 2.3 适配 `codeagent_transcript_compat_handover.rs` 与相关测试辅助，保持交接、迁移、删除行为

## 3. 列表合并兼容插槽子会话

文件与依据见 design.md 的 D3。

- [x] 3.1 Write tests for 子会话列表合并、主后端优先、数量限制与 `list_session_ids` 包含兼容子会话
- [x] 3.2 Implement `list_sub_transcripts` 合并与 `merge_compat_session_ids` 包含子会话

## 4. 验证与提交

- [x] 4.1 运行契约仓相关测试与检查（`cargo test -p context-management-contracts --test compat_legacy_data`、`cargo fmt --all -- --check` 通过）
- [x] 4.2 运行验证：修改文件 `rustfmt --edition 2024 --check`、`cargo test --offline --locked -p codeagent-plugin-session-management --test integration codeagent_transcript_compat`（36 个用例通过）、`cargo test --offline --locked -p codeagent-plugin-session-management --lib`（1312 个通过/1 ignored）、`cargo check --offline --locked -p codeagent-plugin-session-management --all-targets`、`cargo clippy -p codeagent-plugin-session-management --lib --tests --no-deps`（修改文件无新增告警）、`python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`
- [x] 4.3 整理 Core 提交，更新 tasks 勾选

## 5. 翻译环境、首次存在性一致性与会话操作前置检查

文件与依据见 design.md 的 D5、D6。

- [x] 5.1 契约新增 `TranscriptStoreEnvironment` / `TranscriptTranslateEnvironment`，`transcript_translate` 接收 `session_data_dir` 与环境；JSONL 后端暴露存储环境
- [x] 5.2 翻译过程记录开始/完成/失败日志与耗时；导入日志记录总耗时（仅内部标识与分类，不记录绝对路径）
- [x] 5.3 Write tests for 首次/并发 `session_exists` 等待翻译、翻译环境落点、兼容会话操作先检查并打开：补充兼容集成测试
- [x] 5.4 Implement `Session::ensure_exists` / `ensure_open`，为会话服务与插件 HTTP 入口的会话操作补齐存在性前置检查
- [x] 5.5 运行回归：兼容集成测试、会话集成测试、库测试、全集成测试（仅环境相关用例受临时目录/既有插件依赖影响）与 `cargo check --all-targets`
