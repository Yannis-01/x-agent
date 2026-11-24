-- 保留检查点时禁止删除审批记录，防止遗留消费入口把它视为未绑定检查点。
CREATE TABLE IF NOT EXISTS checkpoint_approval_links (
    checkpoint_id TEXT PRIMARY KEY REFERENCES checkpoints(checkpoint_id) ON DELETE CASCADE,
    approval_id TEXT NOT NULL UNIQUE REFERENCES approval_requests(approval_id) ON DELETE RESTRICT
);
