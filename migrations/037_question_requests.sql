-- 问答请求的持久事实。
--
-- 挂起状态本身以进程内登记表为准（进程重启即作废），这张表保存的是问答的
-- 完整生命周期：谁问了什么、用户怎么答、以什么理由收口，供 `GET /question`
-- 对账和会话历史回读使用。
CREATE TABLE question_requests (
    request_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(session_id) ON DELETE CASCADE,
    turn_id TEXT,
    owner_id TEXT NOT NULL,
    directory TEXT NOT NULL,
    questions_json TEXT NOT NULL,
    tool_json TEXT,
    agent_json TEXT,
    state TEXT NOT NULL,
    metadata_json TEXT,
    rejection_reason TEXT,
    created_at TEXT NOT NULL,
    settled_at TEXT
);

CREATE INDEX idx_question_pending
    ON question_requests(session_id, created_at)
    WHERE state = 'pending';

CREATE INDEX idx_question_owner
    ON question_requests(owner_id, state, created_at);
