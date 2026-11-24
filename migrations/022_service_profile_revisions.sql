-- 实例的有效配置使用现有快照表。递增记录提供 CAS、确切回滚点和幂等回执。
CREATE TABLE IF NOT EXISTS service_profile_revisions (
    revision INTEGER PRIMARY KEY CHECK(revision > 0),
    snapshot_id TEXT NOT NULL UNIQUE REFERENCES config_snapshots(snapshot_id),
    previous_id TEXT REFERENCES config_snapshots(snapshot_id),
    operation TEXT NOT NULL CHECK(operation IN ('initialize', 'apply', 'rollback', 'rebase')),
    rollback_id TEXT REFERENCES config_snapshots(snapshot_id),
    command_key TEXT NOT NULL UNIQUE,
    command_digest TEXT NOT NULL,
    admission_digest TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    device_id TEXT,
    changes_json TEXT NOT NULL CHECK(json_valid(changes_json)),
    CHECK((revision=1)=(previous_id IS NULL)),
    CHECK((operation='rollback')=(rollback_id IS NOT NULL))
) STRICT;
