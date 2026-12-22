## 1. usage SQLite 存储

- [x] 1.1 Write tests：`usage_store` 内存库建表、写入九列与可空列 `NULL` 口径
- [x] 1.2 Implement：新增 `codeagent/context/usage_store.rs`，参照 `SqliteMetaStore` 提供
  `SqliteUsageStore::open`/`open_in_memory`/`insert` 与 `USAGE_SCHEMA`
- [x] 1.3 Implement：新增 `ContextPluginConfig { config_home }`，解析 `{config_home}/usage.db`

## 2. context 插件订阅与落表

- [x] 2.1 Write tests：`ContextPlugin` 派发 `post/model-request` 写入 `usage.db`，字段映射与
  下游决策透传正确；缺失可选字段的退化场景
- [x] 2.2 Implement：`ContextPlugin` 以 `around` 订阅 `ModelRequestFinishedEvent`，按约定字段
  构造行并懒打开存储写入；失败只记固定 warn 日志
- [x] 2.3 Implement：bootstrap `mount_context` 给 `ContextPlugin` 传入会话配置根；更新测试挂载点

## 3. 验证与收尾

- [x] 3.1 `cargo test -p codeagent-plugin-session-management` 通过
- [x] 3.2 改动文件已 rustfmt；`cargo clippy -p codeagent-plugin-session-management --all-targets`
  与 `cargo doc` 无新增告警（仅余基线既有 rustdoc 错误与无关格式差异）
- [x] 3.3 `cargo check --workspace --all-targets --locked`、`python -B scripts/check_test_layout.py`、
  `python -B scripts/check_plugin_boundaries.py`
- [x] 3.4 `openspec validate context-usage-table-quick --strict`
- [x] 3.5 审查并清理本任务产生的临时持久化内容
