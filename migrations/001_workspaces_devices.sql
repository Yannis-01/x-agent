PRAGMA foreign_keys = ON;
CREATE TABLE IF NOT EXISTS workspaces (workspace_id TEXT PRIMARY KEY, owner_id TEXT NOT NULL, root_path TEXT NOT NULL, policy_snapshot_id TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, UNIQUE(owner_id, root_path));
CREATE TABLE IF NOT EXISTS devices (device_id TEXT PRIMARY KEY, owner_id TEXT NOT NULL, keychain_reference TEXT NOT NULL, registered_at TEXT NOT NULL, revoked_at TEXT);
