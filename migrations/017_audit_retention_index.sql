-- 排除相对时间和操作回执，避免旧记录阻塞过期扫描或影响备份幂等。
CREATE INDEX IF NOT EXISTS idx_audit_retention_due
ON audit_records(julianday(retention_until), audit_id)
WHERE retention_until GLOB '[0-9][0-9][0-9][0-9]-*'
  AND action NOT IN ('backup.create', 'backup.publish');
