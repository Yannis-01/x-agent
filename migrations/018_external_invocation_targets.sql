-- 外部副作用由精确的已签名包和能力负责，重启不能改用同版本的另一份包。
CREATE TABLE IF NOT EXISTS external_invocation_targets (
    invocation_id TEXT PRIMARY KEY REFERENCES invocations(invocation_id) ON DELETE CASCADE,
    package_digest TEXT NOT NULL CHECK (length(package_digest) = 64 AND package_digest NOT GLOB '*[^0-9a-f]*'),
    capability TEXT NOT NULL CHECK (length(capability) BETWEEN 1 AND 128),
    action TEXT NOT NULL CHECK (length(action) BETWEEN 1 AND 128)
) STRICT, WITHOUT ROWID;

-- 产物清理、导出和审批证据保留共享同一份托管能力定义。
CREATE VIEW IF NOT EXISTS managed_artifact_invocations AS
SELECT i.*
FROM invocations i LEFT JOIN external_invocation_targets target USING(invocation_id)
WHERE (i.kind = 'Tool' AND i.plugin_id = 'codeagent.tool.artifact' AND target.invocation_id IS NULL)
   OR (i.kind = 'Executor' AND target.capability = 'executor.save_note' AND target.action = 'save_note');
