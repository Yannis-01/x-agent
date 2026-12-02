-- SSE 事件总线独立表：与 Core events 表序号空间、主键和校验语义完全隔离。
-- sequence 是 EventBus 进程内全局单调递增序号，不参与 Core per-session
-- 连续性校验；本表只作短窗口回放缓存，不做权威事件校验。
CREATE TABLE IF NOT EXISTS event_backlog (
  id          TEXT PRIMARY KEY,
  sequence    INTEGER NOT NULL,
  session_id  TEXT,
  type        TEXT NOT NULL,
  payload     TEXT NOT NULL,
  replay_strategy TEXT NOT NULL DEFAULT 'always',
  created_at  INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_backlog_session ON event_backlog(session_id);
CREATE INDEX IF NOT EXISTS idx_backlog_created ON event_backlog(created_at);
CREATE INDEX IF NOT EXISTS idx_backlog_sequence ON event_backlog(sequence);
