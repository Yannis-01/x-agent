-- 私有状态按签名工件分离。迁移结果在成功切流回执提交前只存在于暂存记录。
CREATE TABLE IF NOT EXISTS plugin_private_states (
    plugin_id TEXT NOT NULL,
    plugin_version TEXT NOT NULL,
    package_sha256 TEXT NOT NULL CHECK(length(CAST(package_sha256 AS BLOB))=64 AND package_sha256 NOT GLOB '*[^0-9a-f]*'),
    schema_sha256 TEXT NOT NULL CHECK(length(CAST(schema_sha256 AS BLOB))=64 AND schema_sha256 NOT GLOB '*[^0-9a-f]*'),
    state_sha256 TEXT NOT NULL CHECK(length(CAST(state_sha256 AS BLOB))=64 AND state_sha256 NOT GLOB '*[^0-9a-f]*'),
    state_json BLOB NOT NULL CHECK(length(state_json) BETWEEN 1 AND 65536),
    PRIMARY KEY(plugin_id, plugin_version, package_sha256)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS plugin_state_migrations (
    command_digest TEXT PRIMARY KEY NOT NULL,
    plugin_id TEXT NOT NULL,
    source_version TEXT NOT NULL,
    source_package_sha256 TEXT NOT NULL,
    source_schema_sha256 TEXT NOT NULL,
    source_state_sha256 TEXT NOT NULL,
    target_version TEXT NOT NULL,
    target_package_sha256 TEXT NOT NULL,
    target_schema_sha256 TEXT NOT NULL,
    expected_revision TEXT NOT NULL,
    phase TEXT NOT NULL CHECK(phase IN ('Started','Verified','Committed','Aborted')),
    candidate_state_sha256 TEXT,
    candidate_state_json BLOB CHECK(length(candidate_state_json) BETWEEN 1 AND 65536),
    FOREIGN KEY(plugin_id, source_version, source_package_sha256)
        REFERENCES plugin_private_states(plugin_id, plugin_version, package_sha256),
    CHECK((phase='Verified')=(candidate_state_json IS NOT NULL)),
    CHECK((phase IN ('Verified','Committed'))=(candidate_state_sha256 IS NOT NULL))
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS plugin_state_migration_rollback ON plugin_state_migrations(
    plugin_id, source_version, target_version, phase
);
