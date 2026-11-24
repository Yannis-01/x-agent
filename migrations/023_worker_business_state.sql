CREATE TABLE plugin_private_state_heads (
  plugin_id TEXT NOT NULL, plugin_version TEXT NOT NULL, package_sha256 TEXT NOT NULL,
  revision INTEGER NOT NULL CHECK(revision > 0), state_sha256 TEXT NOT NULL, state_json BLOB NOT NULL,
  PRIMARY KEY(plugin_id, plugin_version, package_sha256),
  FOREIGN KEY(plugin_id, plugin_version, package_sha256)
    REFERENCES plugin_private_states(plugin_id, plugin_version, package_sha256)
);

CREATE TABLE plugin_state_call_receipts (
  plugin_id TEXT NOT NULL, plugin_version TEXT NOT NULL, package_sha256 TEXT NOT NULL,
  activation_revision TEXT NOT NULL, turn_id TEXT NOT NULL REFERENCES turns(turn_id) ON DELETE CASCADE,
  call_key TEXT NOT NULL, input_sha256 TEXT NOT NULL, output TEXT NOT NULL, output_sha256 TEXT NOT NULL,
  resulting_revision INTEGER NOT NULL CHECK(resulting_revision >= 0), resulting_sha256 TEXT NOT NULL,
  PRIMARY KEY(plugin_id, plugin_version, package_sha256, activation_revision, turn_id, call_key),
  FOREIGN KEY(plugin_id, plugin_version, package_sha256)
    REFERENCES plugin_private_states(plugin_id, plugin_version, package_sha256)
);
CREATE INDEX plugin_state_calls_turn_idx ON plugin_state_call_receipts(turn_id);
