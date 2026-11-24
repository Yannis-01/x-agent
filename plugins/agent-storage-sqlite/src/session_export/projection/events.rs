//! 按事件类型和公开协议版本选取安全字段。未知事件保留时序和摘要。

pub(super) const PROJECTION: &str = "
    WITH owned_events AS (
      SELECT event_id, turn_id, sequence, event_type, event_version, payload_digest, occurred_at,
        CASE WHEN json_valid(payload_json) THEN payload_json ELSE '{}' END AS source
      FROM events e WHERE e.session_id=?1
        AND (e.turn_id IS NULL OR EXISTS (
          SELECT 1 FROM turns t WHERE t.turn_id=e.turn_id AND t.session_id=e.session_id))
    ) SELECT json_object('event_id', event_id, 'turn_id', turn_id, 'sequence', sequence,
      'event_type', event_type, 'event_version', event_version, 'payload_digest', payload_digest,
      'occurred_at', occurred_at, 'data', json(CASE WHEN event_version=1 THEN CASE
        WHEN event_type IN (
          'TurnAccepted','TurnStarted','TurnWaitingApproval','TurnApprovalResumed',
          'TurnApprovalExpired','TurnApprovalDenied','TurnApprovalCancelled','TurnResumed',
          'TurnNeedsReconciliation','TurnFailedAfterReconciliation','TurnCancelled',
          'TurnSuspended','TurnCompleted','TurnFailed','SessionArchived','SessionRestored'
        ) THEN json_object(
          'state', CASE WHEN json_extract(source,'$.state') IN
            ('Active','Idle','Archived','Created','Admitted','Running','WaitingApproval','Paused',
             'Suspended','Reconcile','Committing','Completed','Cancelled','Failed','RecoveryError')
            THEN json_extract(source,'$.state') END,
          'state_version', CASE WHEN json_type(source,'$.state_version')='integer'
            THEN json_extract(source,'$.state_version') END,
          'queue_sequence', CASE WHEN event_type='TurnAccepted'
            AND json_type(source,'$.queue_sequence')='integer' THEN json_extract(source,'$.queue_sequence') END,
          'outcome', CASE
            WHEN event_type='TurnCompleted' THEN 'completed'
            WHEN event_type IN ('TurnFailed','TurnFailedAfterReconciliation') THEN 'failed'
            WHEN event_type='TurnCancelled' THEN 'cancelled' END)
        WHEN event_type='ApprovalResolved' THEN json_object(
          'decision', CASE WHEN json_extract(source,'$.decision') IN ('approved','denied','cancelled')
            THEN json_extract(source,'$.decision') END,
          'turn_state_version', CASE WHEN json_type(source,'$.turn_state_version')='integer'
            THEN json_extract(source,'$.turn_state_version') END)
        WHEN event_type IN ('InvocationCompleted','InvocationReconciled','InvocationNotPublished',
          'InvocationOutcomeUnknown','ProviderCallFinished') THEN json_object(
          'outcome', CASE event_type
            WHEN 'InvocationCompleted' THEN 'completed'
            WHEN 'InvocationReconciled' THEN 'reconciled'
            WHEN 'InvocationNotPublished' THEN 'not_published'
            WHEN 'InvocationOutcomeUnknown' THEN 'unknown'
            WHEN 'ProviderCallFinished' THEN CASE json_extract(source,'$.phase')
              WHEN 'Completed' THEN 'completed'
              WHEN 'Failed' THEN 'failed'
              WHEN 'Cancelled' THEN 'cancelled' END END)
        ELSE '{}' END ELSE '{}' END)) FROM owned_events ORDER BY sequence";
