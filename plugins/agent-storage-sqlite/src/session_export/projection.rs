//! 导出只读取字段白名单，不复制表记录或包含内部凭据的运行配置。

mod events;

pub(super) const SECTIONS: &[(&str, &str)] = &[
    ("branches.json", "SELECT json_object('branch_id', branch_id, 'parent_branch_id', parent_branch_id,
       'fork_event_id', fork_event_id, 'config_snapshot_id', config_snapshot_id, 'created_at', created_at)
       FROM session_branches WHERE session_id=?1 ORDER BY branch_id"),
    // 运行时以纯文本保存用户输入，以 JSON 字符串保存助手输出。
    ("messages.json", "SELECT json_object('message_id', m.message_id, 'branch_id', m.branch_id,
       'turn_id', m.turn_id, 'role', m.role, 'content', CASE m.role
         WHEN 'user' THEN m.content_json
         WHEN 'assistant' THEN CASE WHEN json_valid(m.content_json) THEN
           CASE WHEN json_type(m.content_json)='text' THEN json_extract(m.content_json, '$') END END END,
       'content_digest', m.content_digest, 'created_at', m.created_at)
       FROM messages m JOIN session_branches b ON b.branch_id=m.branch_id AND b.session_id=m.session_id
       WHERE m.session_id=?1 AND (m.turn_id IS NULL OR EXISTS
         (SELECT 1 FROM turns t WHERE t.turn_id=m.turn_id AND t.session_id=m.session_id))
       ORDER BY m.created_at, m.message_id"),
    ("turns.json", "SELECT json_object('turn_id', turn_id, 'branch_id', branch_id, 'state', state,
       'state_version', state_version, 'input_message_id', input_message_id,
       'config_snapshot_id', config_snapshot_id, 'created_at', created_at,
       'updated_at', updated_at, 'completed_at', completed_at) FROM turns WHERE session_id=?1 ORDER BY turn_id"),
    ("invocations.json", "SELECT json_object('invocation_id', i.invocation_id, 'turn_id', i.turn_id,
       'kind', i.kind, 'plugin_id', i.plugin_id, 'plugin_version', i.plugin_version, 'phase', i.phase,
       'side_effect_state', i.side_effect_state, 'retry_count', i.retry_count,
       'started_at', i.started_at, 'completed_at', i.completed_at) FROM invocations i
       JOIN turns t USING(turn_id) WHERE t.session_id=?1 ORDER BY i.invocation_id"),
    ("events.json", events::PROJECTION),
    ("configuration.json", "SELECT json_object('snapshot_id', snapshot_id, 'source_digest', source_digest,
       'schema_version', schema_version, 'created_at', created_at) FROM config_snapshots
       WHERE snapshot_id IN (SELECT config_snapshot_id FROM sessions WHERE session_id=?1
         UNION SELECT config_snapshot_id FROM session_branches WHERE session_id=?1
         UNION SELECT config_snapshot_id FROM turns WHERE session_id=?1) ORDER BY snapshot_id"),
];

// 保留外键缺失的历史引用。旧表允许混用存储类型，先校验类型再解码或构造 JSON。
pub(super) const REFERENCES: &str = "
    SELECT a.content_digest, a.size_bytes, a.media_type, a.storage_reference,
      a.attachment_id IS NOT NULL AND a.owner_id=w.owner_id AND a.state='Available'
      AND typeof(a.content_digest)='text' AND typeof(a.size_bytes)='integer'
      AND typeof(a.media_type)='text' AND typeof(a.storage_reference)='text'
      AND (r.turn_id IS NULL OR EXISTS (SELECT 1 FROM turns t WHERE t.turn_id=r.turn_id AND t.session_id=r.session_id))
      AND (r.invocation_id IS NULL OR EXISTS (
        SELECT 1 FROM invocations i JOIN turns t USING(turn_id)
        WHERE i.invocation_id=r.invocation_id AND t.session_id=r.session_id
          AND (r.turn_id IS NULL OR t.turn_id=r.turn_id))),
      CASE WHEN typeof(r.attachment_id)='text' AND typeof(r.reference_kind)='text'
        AND typeof(r.turn_id) IN ('null', 'text') AND typeof(r.invocation_id) IN ('null', 'text')
        AND typeof(a.content_digest)='text'
      THEN json_object('attachment_id', r.attachment_id, 'turn_id', r.turn_id, 'invocation_id', r.invocation_id,
        'kind', r.reference_kind, 'path', 'attachments/' || a.content_digest) END
    FROM attachment_references r LEFT JOIN attachments a USING(attachment_id)
    JOIN sessions s USING(session_id) JOIN workspaces w USING(workspace_id)
    WHERE r.session_id=?1 ORDER BY a.content_digest, r.reference_kind";
