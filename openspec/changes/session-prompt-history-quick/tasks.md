# 会话输入历史插件增量任务

## 1. 存储与排序（prompt_history/store.rs）

文件及依据见 design.md 的文件结构表；本次用户已同意在 `session-controller` crate 内新增独立 Cordis 插件，并只做只读端点加内部 `record`。

- [x] 1.1 Write tests：尾部窗口的半行丢弃、损坏行跳过、目录末尾分隔符归一化、`NaN` 时间戳排序、空白输入拒绝。
- [x] 1.2 Implement：`HistoryEntry` 序列化、`PromptHistory::{record, recent}`、有界尾部读取与 `spawn_blocking` 包装、写入串行化。
- [x] 1.3 Update：模块导读与公开项文档注释。

## 2. 端点与插件装配

- [x] 2.1 Write tests：按目录过滤、当前会话优先、缺省/显式上限、越界与缺参 400、未鉴别 401、退役后 404（真实 HTTP 路由）。
- [x] 2.2 Implement：`api/history.rs` 注册 `GET /api/v2/session/history` 并映射错误；`plugin/prompt_history.rs` 的 `PromptHistoryPlugin` 与配置。
- [x] 2.3 Implement：`lib.rs` / `plugin.rs` / `api/mod.rs` 挂载点与导出，`Cargo.toml` 补 `serde/derive` 与 `tempfile`。
- [x] 2.4 Update：bootstrap 在会话路由后挂载插件，配置根取 `<data-dir>/.cac` 并校验 `FiberState::Active`。

## 3. 验证与收尾

- [x] 3.1 Verify：`cargo fmt --check`、`cargo check -p codeagent-plugin-session-controller --all-targets`、包内测试、`cargo clippy -p codeagent-plugin-session-controller --all-targets`。
- [x] 3.2 Verify：`python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`、`cargo check --workspace --all-targets --locked`。
- [x] 3.3 Review：持久化内容清理审查——无临时脚本与测试输出残留；`contracts/openapi/` 与 `clients/agent-client-sdk/rust/src/gen/` 是按 CI 流程重新生成的忽略目录，保留以便复跑 workspace 检查。
