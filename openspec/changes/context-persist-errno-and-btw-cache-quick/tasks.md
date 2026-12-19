# 任务

## 1. 落盘错误按 errno 归因

- [x] 1.1 Write tests：`tests/unit/codeagent/context_persist/media.rs` 覆盖 ENOSPC / EROFS / EACCES / 未映射码 / 无码回退文本，以及 `io_from` 传递 `raw_os_error()`。
- [x] 1.2 Implement：契约 `MediaError::Io` 改为 `{ message, errno }` 并加 `io` / `io_from`；媒体写入与 `read_dir` 失败用 `raw_os_error()` 填 errno；`classify_media_error` 先按码、后回退文本，新增按平台映射的 `errno_name_from_code`。
- [x] 1.3 Update：契约 doc 写清「只搬运事实、归因在落盘回执层」与跨平台语义；`context_persist` 模块文档表与 TODO 收口。

## 2. 旁路提问会话级缓存

- [x] 2.1 Write tests：同一问题两次只发一次模型请求；换问题覆盖后重新分发；缓存条目的恢复/覆盖/隔离/清理语义。
- [x] 2.2 Implement：`context_btw/cache.rs` 会话级缓存（每会话最近一次问答，无 TTL/容量）；`runner` 两个入口先查缓存、命中不组装快照不调模型，成功后写缓存。
- [x] 2.3 Update：`context_btw` 模块文档把 `sideQuestionCache` 的 TODO 收口为实现说明，并引用设计编号。

## 3. 设计未定义的三项自留项（不实现）

- [x] 3.1 Update：`self_retained.rs` 的 `TODO(design)` 改写为 `NOTE(未实现：无单价数据源)`（`budget_usd`）与 `BLOCKED(design)`（`changed_files`、`critical_system_reminder`），各自写明设计文档与章节依据；不新增规则表、不注册价格配置、不接 file-backup。

## 4. 收口

- [x] 4.1 Verify：`openspec validate --strict`、`cargo fmt`、clippy、`cargo check --workspace --all-targets --locked`、目标 crate 测试、两个门禁脚本。
- [x] 4.2 黑盒：真实 Core + `prompt_async`/`side-question`——同一问题第二次命中缓存（无第二次模型请求）；落盘失败 errno 以单测替代（本机造不出只读目录/配额失败）。
- [x] 4.3 提交：rebase `origin/master`、单 commit、`[Feature]` 标题、`.gitmessage` 模板；更新现有 PR 描述并等 CI 绿。
