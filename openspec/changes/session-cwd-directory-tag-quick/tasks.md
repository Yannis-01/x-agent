## 1. 登记表目录更新

- [x] 1.1 先写单元测试：`SessionFactsIndex`、`SessionFactsCache`、`SessionPublicFactsIndex` 收到目录变更后更新已登记条目并保留其他事实，未登记会话不新增
- [x] 1.2 Implement `SessionFactsIndex::record_directory` 并在 `SessionMetaPlugin` 注册 `SessionCwdChangeEvent` 同步观察者
- [x] 1.3 Implement `SessionFactsCache::set_directory` / `observe_cwd_changes` 并在 `SessionPlugin::apply` 注册
- [x] 1.4 Implement `SessionPublicFactsIndex` 目录更新并在 context 的 `register_recovery` 注册 `SessionCwdChangeEvent` 观察者

## 2. 集成回归测试

- [x] 2.1 Write plugin test：挂载真实会话栈与公开事件映射记录器，A→B 切换后写元数据，断言接收工作区为 B、事件目录标签为 B、元数据内容包括本次写入
- [x] 2.2 Write context 用量事件目录标签跟随 cwd_change 的覆盖（复用现有用量测试夹具）
- [x] 2.3 Run targeted tests 确认修复前失败、修复后通过

## 3. 验证

- [x] 3.1 对本次改动文件执行 `rustfmt --check`；`cargo clippy -p codeagent-plugin-session-management --all-targets --no-deps -- -D warnings` 确认无新增警告（仓库既有 package 警告仍在；本机 D 盘空间不足未运行全 workspace check）
- [x] 3.2 相关 crate 测试与 `python -B scripts/check_test_layout.py`
- [x] 3.3 提交并按 openspec 记录完成状态
