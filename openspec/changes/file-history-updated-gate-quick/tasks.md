# 文件历史事件门控任务

## 1. 实现与测试

- [x] 1.1 Write tests：`file-backup` 集成测试覆盖「检查点（无变化）不发布」「编辑落库发布一次」「回退成功发布一次」「回退幂等跳过不发布」，用记录型 `FileBackupEvents` 假实现；插件级用例经真实事件总线验证「轮次内 `Edit` / `Write` 各发布一次」「无变化的检查点不追加」。
- [x] 1.2 Implement：`FileBackup::checkpoint` 去掉无条件发布，改为纯空操作并更新注释与契约说明。
- [x] 1.3 Implement：`FileBackup::rollback` 在文件恢复成功、记录置 `reverted` 后发布一次事件；幂等闸门不发布。
- [x] 1.4 Update：`codeagent/file_backup/events.rs` 端口文档注明发布时机（编辑落库、回退成功）。
- [x] 1.5 Verify：`openspec validate file-history-updated-gate-quick --strict`、`cargo fmt`、`cargo clippy`（无新增）、crate 测试、`check_test_layout.py` 与 `check_plugin_boundaries.py`。
