# 状态简报用量装配异步化

## 1. 去掉阻塞桥

- [x] 1.1 `StatuslineUsage::current_usage` 改异步（`BoxFuture`），`MeterUsage` await 工具清单。
- [x] 1.2 `fill_context_window` 改 `async fn`，`load` await；删除 `block_on` 与 `TODO(contracts)`，
  在模块文档写清采用的方案（端口异步化，不引入缓存）。
- [x] 1.3 装配测试里的 `StatuslineUsage` 替身同步改为异步实现。

## 2. 删除无设计依据的实现

- [x] 2.1 删除 `statusLineCost` 单价表注册、单价解析与花费折算（`cost` 按设计由客户端给）。
- [x] 2.2 删除 `permissions.additionalDirectories` 回填与 `StatuslineSettings::effective` 端口
  （`addedDirs` 按设计由客户端给）。
- [x] 2.3 删除对应的单测、装配端到端用例与 `SessionUsageTotals` 结构化改造，`session_usage.rs`
  回到原样。

## 3. 验证与交付

- [x] 3.1 `cargo fmt`、`cargo clippy -p codeagent-plugin-session-management --all-targets`、
  `cargo check -p codeagent-plugin-session-management --all-targets --locked`、crate 测试、
  `check_plugin_boundaries.py` / `check_test_layout.py`。
- [x] 3.2 黑盒：真实 Core + `prompt_async` 一轮对话，状态栏命令输出一次；确认无阻塞告警、
  `addedDirs` 与 `cost` 与请求体逐字一致（原样透传）。
- [x] 3.3 同分支单 commit 更新现有 PR（rebase `origin/master`），CI 到绿。
