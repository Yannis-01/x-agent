## Why

Core 的会话类持久化约定挂在配置根 `<data-dir>/.cac/` 下：会话转录（`projects/`）、会话媒体（`media.db` 与 `projects/*/<sid>/media/`）、输入历史与 teams 都落在其下，`docs/model-inference-usage.md` 也按这个布局描述会话数据目录。`bootstrap` 装配时已经算出会话数据的配置根 `config_home`（`runtime_plugins.rs` 的 `mount_context`，未指定 ACP 会话根时即 `<data-dir>/.cac`），但给 `session-meta` 与 `file-backup` 传路径时绕过了它，直接拼在数据目录根上：

- `session-meta`：`db_path = <data-dir>/session_meta.db`（服务端装配与 CLI 的 `SessionLoader::open` 各一处）
- `file-backup`：`db_path = <data-dir>/file_history.db`、`backup_root = <data-dir>/file_backups/`

现网数据目录里因此同时存在 `<data-dir>/session_meta.db`、`file_history.db`、`file_backups/` 与 `<data-dir>/.cac/{media.db,projects/}`，同一类会话数据被拆在两层。

## What Changes

- `bootstrap`：`mount_context` 与 CLI `SessionLoader::open` 把这三个存储改到会话数据的配置根 `config_home` 下，与转录、媒体同根。`session-meta` 不再显式给 `db_path`，由插件按既有规则解析为 `{config_home}/session_meta.db`；`file-backup` 的数据库与备份目录分别为 `{config_home}/file_history.db`、`{config_home}/file_backups/`。
- 不做存量搬迁（按需求方决定）：数据目录根下旧版本留下的文件原样保留，启动时不移动、不删除，也不再读取；三个存储一律在 `.cac/` 下打开，不存在时新建。
- 更新两处按旧位置断言的既有测试（`backup_scheduler` 的恢复演练、`revert_context_http`），新增一个集成测试固定新位置与「旧文件不动」。
- 不改 `session-management` 插件的代码与契约。

## Capabilities

### New Capabilities

- `session-storage-layout`：session-meta 与 file-backup 的存储固定在 `<data-dir>/.cac/` 下；旧位置留下的文件不搬迁、不读取。

### Modified Capabilities

无已发布的其他 openspec 条目。

## Impact

- 代码：仅 `crates/core/bootstrap`（`src/service/runtime_plugins.rs`、`src/cli/command_host.rs`，以及 `tests/` 下对应测试）。插件 crate、契约与 `Cargo.toml` 不变。
- 行为变化：
  - 全新安装：三个存储直接创建在 `<data-dir>/.cac/`。宿主指定了 ACP 会话根时，配置根是该会话根下的 `.cac/`，三个存储随会话数据落在那里。
  - 升级：旧位置的文件不再被读取。已有会话的文件回滚历史（`file_history.db` 与 `file_backups/`）因此不可见；需要保留时，应在升级前把这三项手工移到 `.cac/` 下。session-meta 按插件设计是从转录重建的缓存，这一点本次未单独验证。
  - 按旧路径查找这些文件的外部脚本需要改路径。已知两处：`scripts/check_shared_execution.py`、`scripts/check_shared_files.py`（不在本次范围内，待其负责人处理）。
- 不在范围：`workspace_management.db`、agent-kernel 的库、`skills.json`、`mcp-resources/`、`tasks/`、`task-outputs/`、`plugins/` 等其他落在 `.cac` 之外的存储，以及宿主自身的基础设施目录（`db/`、`backups/`、`events/` 等）。
