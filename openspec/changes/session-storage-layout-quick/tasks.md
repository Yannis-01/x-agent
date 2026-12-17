## 1. 装配改到 `.cac`

- [x] 1.1 Update tests for 存储位置：`backup_scheduler` 恢复演练改读 `<data-dir>/.cac/session_meta.db`；`revert_context_http` 改读 `<data-dir>/.cac/file_backups`；新增集成测试：全新数据目录启动真实服务后两个数据库在 `.cac/` 下，根下预置的旧文件内容不变
- [x] 1.2 Implement `mount_context`：`session-meta` 不传 `db_path`，`file-backup` 的库与备份目录取 `config_home`
- [x] 1.3 Implement CLI `SessionLoader::open`：`session-meta` 改到 `config_home`

## 2. 验证

- [x] 2.1 验证：改动文件 `rustfmt --check`（`cargo fmt --all` 在本工作树因路径过长无法遍历）、`cargo check --workspace --all-targets --locked`、相关测试、`cargo clippy -p core-bootstrap --all-targets --no-deps`（改动文件无警告）、`python -B scripts/check_test_layout.py`
- [x] 2.2 黑盒验证：进程内启动真实服务（`tests/session_storage_layout.rs`），确认两个数据库出现在 `.cac/` 下、数据目录根下不出现备份目录、旧位置文件未被改动
