-- 人工维护是独立于启动故障告警的可写主库状态，回执与状态、审计一起提交。
CREATE TABLE operator_maintenance_commands (
    revision INTEGER PRIMARY KEY CHECK(revision > 0),
    key_digest TEXT NOT NULL UNIQUE CHECK(length(key_digest) = 64),
    request_id TEXT NOT NULL UNIQUE,
    expected_revision INTEGER NOT NULL CHECK(expected_revision >= 0 AND revision - 1 = expected_revision),
    action TEXT NOT NULL CHECK(action IN ('enter', 'exit')),
    token_digest TEXT NOT NULL CHECK(length(token_digest) = 64),
    phase TEXT NOT NULL CHECK(
        (action = 'enter' AND phase IN ('draining', 'maintenance')) OR
        (action = 'exit' AND phase = 'ready')
    )
) STRICT;

CREATE TABLE operator_maintenance_state (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    revision INTEGER NOT NULL CHECK(revision >= 0),
    phase TEXT NOT NULL CHECK(phase IN ('ready', 'draining', 'maintenance')),
    CHECK(revision <> 0 OR phase = 'ready')
) STRICT;

INSERT INTO operator_maintenance_state(singleton, revision, phase) VALUES (1, 0, 'ready');
