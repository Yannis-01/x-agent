-- 记录已投影的精确离线安装。审计过期后仍去重，恢复旧备份时可由已验签收据补齐。
CREATE TABLE IF NOT EXISTS plugin_install_audit_receipts (
    plugin_id TEXT NOT NULL,
    plugin_version TEXT NOT NULL,
    package_sha256 TEXT NOT NULL UNIQUE CHECK(length(package_sha256) = 64),
    receipt_sha256 TEXT NOT NULL CHECK(length(receipt_sha256) = 64),
    PRIMARY KEY (plugin_id, plugin_version)
);
