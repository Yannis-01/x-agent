-- 旧版 rusqlite 初始化已经创建这些索引，补齐仅使用迁移脚本的新库。
CREATE INDEX IF NOT EXISTS idx_sessions_workspace_state ON sessions(workspace_id, state, updated_at);
CREATE INDEX IF NOT EXISTS idx_turns_session_state ON turns(session_id, state, updated_at);
CREATE INDEX IF NOT EXISTS idx_events_session_type ON events(session_id, event_type, sequence);
CREATE INDEX IF NOT EXISTS idx_event_cursors_session_sequence ON event_cursors(session_id, durable_sequence);
