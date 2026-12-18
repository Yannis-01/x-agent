## Purpose

规定上下文会话存储（session-meta 数据库、file-backup 数据库与备份目录）在数据目录下的位置。

## ADDED Requirements

### Requirement: Session stores live under the config home

`bootstrap` 装配 session-meta 与 file-backup 时，SHALL 把它们的存储放在会话数据的配置根下（`mount_context` 的 `config_home`；未指定 ACP 会话根时即 `<data-dir>/.cac/`）：session-meta 数据库为 `.cac/session_meta.db`，file-backup 数据库为 `.cac/file_history.db`，备份目录为 `.cac/file_backups/`。服务端装配与 CLI 的会话加载入口 SHALL 使用相同位置。

#### Scenario: Fresh installation
- **WHEN** 数据目录是全新的
- **THEN** session-meta 数据库与 file-backup 数据库创建在 `<data-dir>/.cac/` 下；数据目录根下不出现 `session_meta.db`、`file_history.db` 或 `file_backups/`

### Requirement: Legacy files at the data directory root are left alone

`bootstrap` SHALL NOT 移动、删除或读取数据目录根下旧版本留下的 `session_meta.db`、`file_history.db` 或 `file_backups/`；对应的存储一律在 `.cac/` 下打开，不存在时新建。

#### Scenario: Upgrading an existing data directory
- **WHEN** 数据目录根下有旧版本留下的 `session_meta.db` 与 `file_history.db`
- **THEN** 启动后这两个文件内容不变；服务使用 `.cac/` 下的同名存储
