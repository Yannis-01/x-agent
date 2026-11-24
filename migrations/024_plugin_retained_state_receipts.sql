-- 迁移源来自冻结时的业务版本。其后旧版本恢复写入时，启动仍可复验历史输入。
CREATE TABLE IF NOT EXISTS plugin_state_migration_sources (
    command_digest TEXT PRIMARY KEY REFERENCES plugin_state_migrations(command_digest) ON DELETE CASCADE,
    business_revision INTEGER NOT NULL CHECK(business_revision >= 0),
    state_sha256 TEXT NOT NULL CHECK(length(CAST(state_sha256 AS BLOB))=64 AND state_sha256 NOT GLOB '*[^0-9a-f]*'),
    state_json BLOB NOT NULL CHECK(length(state_json) BETWEEN 1 AND 65536)
) STRICT, WITHOUT ROWID;

-- 旧迁移只允许从版本基准启动。为其补齐来源副本，使缺失证据的行为一致。
INSERT INTO plugin_state_migration_sources(command_digest, business_revision, state_sha256, state_json)
SELECT m.command_digest, 0, s.state_sha256, s.state_json
  FROM plugin_state_migrations m JOIN plugin_private_states s
    ON s.plugin_id=m.plugin_id AND s.plugin_version=m.source_version
   AND s.package_sha256=m.source_package_sha256 AND s.schema_sha256=m.source_schema_sha256
   AND s.state_sha256=m.source_state_sha256
 WHERE m.phase IN ('Started', 'Verified', 'Committed')
ON CONFLICT(command_digest) DO NOTHING;

-- 回滚与停用记录保留的不可变基准和精确选版，不覆写该版本的业务状态。
CREATE TABLE IF NOT EXISTS plugin_state_selection_receipts (
    command_digest TEXT PRIMARY KEY NOT NULL,
    plugin_id TEXT NOT NULL,
    plugin_version TEXT NOT NULL,
    package_sha256 TEXT NOT NULL,
    schema_sha256 TEXT NOT NULL,
    state_sha256 TEXT NOT NULL,
    revision TEXT NOT NULL,
    active INTEGER NOT NULL CHECK(active IN (0,1)),
    UNIQUE(plugin_id, revision),
    FOREIGN KEY(plugin_id, plugin_version, package_sha256)
        REFERENCES plugin_private_states(plugin_id, plugin_version, package_sha256)
) STRICT, WITHOUT ROWID;
