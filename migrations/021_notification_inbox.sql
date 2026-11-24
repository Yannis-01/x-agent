ALTER TABLE notifications ADD COLUMN resource_version INTEGER;
ALTER TABLE notifications ADD COLUMN resource_key TEXT;
ALTER TABLE notification_acknowledgements ADD COLUMN idempotency_digest TEXT;

CREATE UNIQUE INDEX IF NOT EXISTS notification_event_subject
    ON notifications(event_id, subject_id) WHERE resource_version IS NOT NULL;
CREATE INDEX IF NOT EXISTS notification_inbox_subject
    ON notifications(subject_id, state, notification_id) WHERE resource_version IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS notification_ack_idempotency
    ON notification_acknowledgements(subject_id, idempotency_digest)
    WHERE idempotency_digest IS NOT NULL;

CREATE VIEW notification_inbox AS
SELECT n.notification_id, n.event_id, n.subject_id, n.category, n.state, n.created_at, n.resource_version,
       e.session_id, e.turn_id,
       CASE WHEN julianday(n.created_at) + 90 <= julianday('now') THEN 0
            WHEN n.category = 'approval' THEN EXISTS (
                SELECT 1 FROM turns t JOIN checkpoint_approval_links l ON l.checkpoint_id=t.checkpoint_id
                JOIN approval_requests a USING(approval_id) JOIN http_approval_bindings b USING(approval_id)
                WHERE t.turn_id=e.turn_id AND t.session_id=e.session_id AND t.state='WaitingApproval'
                  AND s.state IN ('Active','Idle')
                  AND t.state_version=n.resource_version AND b.turn_state_version=t.state_version
                  AND a.approval_id=n.resource_key AND a.subject_id=n.subject_id
                  AND a.session_id=t.session_id AND a.turn_id=t.turn_id AND a.state='Pending'
                  AND unixepoch(a.expires_at)>unixepoch('now') AND b.decision_idempotency_key IS NULL
            )
            WHEN n.category = 'turn_failure' THEN EXISTS (
                SELECT 1 FROM turns t WHERE t.turn_id=e.turn_id AND t.session_id=e.session_id
                  AND t.state_version=n.resource_version
            )
            ELSE 1 END AS current_resource
FROM notifications n
LEFT JOIN events e ON e.event_id=n.event_id AND n.category IN ('approval', 'turn_failure')
LEFT JOIN sessions s USING(session_id)
LEFT JOIN workspaces w USING(workspace_id)
WHERE n.resource_version IS NOT NULL
  AND (n.category NOT IN ('approval','turn_failure') OR w.owner_id=n.subject_id);
