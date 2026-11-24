CREATE TABLE IF NOT EXISTS turn_admission_receipts (
    queue_entry_id TEXT PRIMARY KEY REFERENCES queue_entries(queue_entry_id),
    turn_id TEXT NOT NULL UNIQUE REFERENCES turns(turn_id),
    client_capabilities_json TEXT NOT NULL,
    admitted_state TEXT NOT NULL,
    admitted_version INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS turn_control_receipts (
    turn_id TEXT NOT NULL REFERENCES turns(turn_id),
    idempotency_key TEXT NOT NULL,
    request_id TEXT NOT NULL,
    command TEXT NOT NULL,
    reason_digest TEXT,
    expected_version INTEGER NOT NULL,
    resulting_state TEXT NOT NULL,
    resulting_version INTEGER NOT NULL,
    PRIMARY KEY (turn_id, idempotency_key)
);

CREATE VIEW IF NOT EXISTS turn_queue_links AS
SELECT queue_entry_id, turn_id FROM turn_admission_receipts
UNION
SELECT q.queue_entry_id, t.turn_id
FROM queue_entries q
JOIN turns t ON t.session_id = q.session_id
JOIN events e ON e.event_id = t.turn_id || ':accepted'
    AND e.turn_id = t.turn_id AND e.session_id = t.session_id
    AND e.event_type = 'TurnAccepted'
WHERE q.queue_sequence = CASE WHEN json_valid(e.payload_json)
    THEN json_extract(e.payload_json, '$.queue_sequence') END
    AND NOT EXISTS (
        SELECT 1 FROM turn_admission_receipts r
        WHERE r.queue_entry_id = q.queue_entry_id OR r.turn_id = t.turn_id
    )
UNION
SELECT q.queue_entry_id, t.turn_id
FROM queue_entries q
JOIN turns t ON t.session_id = q.session_id
    AND q.queue_entry_id = 'queue-' || t.turn_id AND q.input_reference = t.input_message_id
WHERE NOT EXISTS (
    SELECT 1 FROM turn_admission_receipts r
    WHERE r.queue_entry_id = q.queue_entry_id OR r.turn_id = t.turn_id
);
