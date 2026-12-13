-- AgentKernel RunStore durable schema (storage_and_policy.md 5.1/5.2).
-- Logical records: TurnHead, RunRecord/RunBinding, FactRecord, OperationRecord,
-- GrantMirrorRecord, CallRecord/GateRecord projections, plus the internal
-- publish/recovery checkpoint bookkeeping reserved for the coordinators.
-- Counters use SQLite INTEGER (i64); the engine refuses values outside that
-- range with ResourceExhausted instead of wrapping.

CREATE TABLE kernel_turn_head (
    turn_id           TEXT PRIMARY KEY,
    schema_version    INTEGER NOT NULL,
    revision          INTEGER NOT NULL,
    last_commit_seq   INTEGER NOT NULL,
    last_issued_fence INTEGER NOT NULL,
    current_run_id    TEXT
);

CREATE TABLE kernel_run_record (
    turn_id            TEXT NOT NULL,
    run_id             TEXT NOT NULL,
    binding_json       TEXT NOT NULL,
    binding_digest_json TEXT NOT NULL,
    fence              INTEGER NOT NULL,
    admitted_revision  INTEGER NOT NULL,
    state_json         TEXT NOT NULL,
    terminal_json      TEXT,
    PRIMARY KEY (turn_id, run_id)
);

CREATE TABLE kernel_fact (
    turn_id             TEXT NOT NULL,
    commit_seq          INTEGER NOT NULL,
    fact_id             TEXT NOT NULL,
    run_id              TEXT NOT NULL,
    call_id             TEXT,
    operation_id        TEXT NOT NULL,
    occurred_at         TEXT NOT NULL,
    payload_digest_json TEXT NOT NULL,
    payload_json        TEXT NOT NULL,
    schema_version      INTEGER NOT NULL,
    PRIMARY KEY (turn_id, commit_seq),
    UNIQUE (turn_id, fact_id)
);

CREATE INDEX kernel_fact_run_order ON kernel_fact (turn_id, run_id, commit_seq);

CREATE TABLE kernel_operation (
    turn_id             TEXT NOT NULL,
    operation_id        TEXT NOT NULL,
    kind                TEXT NOT NULL,
    request_digest_json TEXT NOT NULL,
    receipt_json        TEXT NOT NULL,
    PRIMARY KEY (turn_id, operation_id)
);

CREATE TABLE kernel_grant_mirror (
    turn_id    TEXT NOT NULL,
    grant_id   TEXT NOT NULL,
    run_id     TEXT NOT NULL,
    call_id    TEXT NOT NULL,
    decision   TEXT NOT NULL,
    state      TEXT,
    grant_json TEXT NOT NULL,
    PRIMARY KEY (turn_id, grant_id)
);

CREATE INDEX kernel_grant_scope ON kernel_grant_mirror (turn_id, run_id, call_id);

CREATE TABLE kernel_call_slot (
    turn_id                  TEXT NOT NULL,
    run_id                   TEXT NOT NULL,
    call_id                  TEXT NOT NULL,
    args_digest_json         TEXT,
    tool_binding_digest_json TEXT,
    phase                    TEXT NOT NULL,
    permit_id                TEXT,
    approval_id              TEXT,
    PRIMARY KEY (turn_id, run_id, call_id)
);

CREATE TABLE kernel_base_outcome (
    turn_id            TEXT NOT NULL,
    run_id             TEXT NOT NULL,
    call_id            TEXT NOT NULL,
    fact_id            TEXT NOT NULL,
    commit_seq         INTEGER NOT NULL,
    result_digest_json TEXT NOT NULL,
    permit_id          TEXT,
    unknown            INTEGER NOT NULL,
    PRIMARY KEY (turn_id, run_id, call_id)
);

CREATE TABLE kernel_outcome_resolved (
    turn_id        TEXT NOT NULL,
    source_fact_id TEXT NOT NULL,
    resolved_json  TEXT NOT NULL,
    PRIMARY KEY (turn_id, source_fact_id)
);

CREATE TABLE kernel_run_projection (
    turn_id              TEXT NOT NULL,
    run_id               TEXT NOT NULL,
    latest_reply_fact_id TEXT,
    reply_count          INTEGER NOT NULL,
    used_tokens          INTEGER NOT NULL,
    PRIMARY KEY (turn_id, run_id)
);

CREATE TABLE kernel_gate_record (
    turn_id             TEXT NOT NULL,
    grant_id            TEXT NOT NULL,
    run_id              TEXT NOT NULL,
    call_id             TEXT NOT NULL,
    permit_json         TEXT NOT NULL,
    operation_id        TEXT NOT NULL,
    request_digest_json TEXT NOT NULL,
    revision            INTEGER NOT NULL,
    commit_seq          INTEGER NOT NULL,
    PRIMARY KEY (turn_id, grant_id)
);

CREATE TABLE kernel_store_counter (
    id               INTEGER PRIMARY KEY CHECK (id = 1),
    next_permit      INTEGER NOT NULL,
    next_system_fact INTEGER NOT NULL
);

INSERT INTO kernel_store_counter (id, next_permit, next_system_fact) VALUES (1, 0, 0);

-- Internal bookkeeping of the publish/recovery coordinators; the RunStore port
-- never advances these rows inside business transactions.
CREATE TABLE kernel_publish_checkpoint (
    turn_id                TEXT PRIMARY KEY,
    evaluated_through      INTEGER NOT NULL DEFAULT 0,
    published_through      INTEGER NOT NULL DEFAULT 0,
    reset_required_through INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE kernel_recovery_checkpoint (
    turn_id                  TEXT NOT NULL,
    run_id                   TEXT NOT NULL,
    fence                    INTEGER NOT NULL,
    source_revision          INTEGER NOT NULL,
    source_facts_digest_json TEXT NOT NULL,
    plan_digest_json         TEXT NOT NULL,
    PRIMARY KEY (turn_id, run_id)
);
