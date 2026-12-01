use codeagent_plugin_configuration_and_feature_flags::{
    ConfigError, ConfigManager, Profile, UpdatePolicy,
};
use core_contracts::config::FileSystemBackend;
use core_contracts::fs::FsAccessMode;

/// SDV for the top-level `fs` Profile section.
/// # Brief
/// `fs.backend` and `fs.cwd` parse from a top-level `fs` mapping.
#[test]
fn sdv_fs_section_parses_at_the_top_level() {
    let profile = Profile::from_yaml("fs", "fs:\n  backend: local\n  cwd: /tmp\n").unwrap();
    assert_eq!(profile.fs.backend, FileSystemBackend::Local);
    assert_eq!(
        profile.fs.cwd.as_deref(),
        Some(std::path::Path::new("/tmp"))
    );
}

/// SDV for the former `core_primitives` key.
/// # Brief
/// A Profile that still uses `core_primitives.fs` is rejected and names the key.
#[test]
fn sdv_former_core_primitives_key_is_rejected() {
    let error = Profile::from_yaml("fs", "core_primitives:\n  fs:\n    backend: local\n")
        .expect_err("the former key is unknown");
    assert!(error.to_string().contains("core_primitives"), "{error}");
}

/// SDV for a relative `fs.cwd`.
/// # Brief
/// A relative cwd is rejected and the error names `fs.cwd`.
#[test]
fn sdv_relative_fs_cwd_is_rejected_with_its_field_path() {
    let error = Profile::from_yaml("fs", "fs:\n  cwd: relative/dir\n")
        .expect_err("a relative cwd is rejected");
    assert!(
        matches!(
            error,
            ConfigError::InvalidField {
                field: "fs.cwd",
                ..
            }
        ),
        "{error}"
    );
}

/// SDV for a read-state limit below the minimum.
/// # Brief
/// `fs.read_state.max_entries: 8` is rejected and the error names `fs.read_state`.
#[test]
fn sdv_read_state_limit_below_the_minimum_is_rejected() {
    let error = Profile::from_yaml("fs", "fs:\n  read_state:\n    max_entries: 8\n")
        .expect_err("a limit below 16 is rejected");
    assert!(
        matches!(
            error,
            ConfigError::InvalidField {
                field: "fs.read_state",
                ..
            }
        ),
        "{error}"
    );
}

#[test]
fn later_layers_cannot_widen_file_access_but_the_first_grant_is_accepted() {
    let mut manager = ConfigManager::new();
    manager
        .apply(
            "install.yaml",
            "security:\n  file_access:\n    workspaces:\n      project:\n        mode: workspace_write\n        writable_roots: [/workspace/project]\n",
            UpdatePolicy::EraReplace,
        )
        .unwrap();
    let revision = manager.current().revision;

    for (origin, yaml) in [
        (
            "mode.yaml",
            "security:\n  file_access:\n    workspaces:\n      project:\n        mode: unrestricted\n",
        ),
        (
            "roots.yaml",
            "security:\n  file_access:\n    workspaces:\n      project:\n        writable_roots: [/workspace/project, /workspace/other]\n",
        ),
        (
            "default.yaml",
            "security:\n  file_access:\n    default:\n      mode: unrestricted\n",
        ),
    ] {
        let error = manager
            .apply(origin, yaml, UpdatePolicy::EraReplace)
            .unwrap_err();
        assert!(
            matches!(
                error,
                ConfigError::WeakerSecurity {
                    field: "security.file_access",
                    ..
                }
            ),
            "{origin}: {error:?}"
        );
        assert_eq!(manager.current().revision, revision);
    }

    manager
        .apply(
            "local.yaml",
            "security:\n  file_access:\n    workspaces:\n      project:\n        mode: read_only\n",
            UpdatePolicy::EraReplace,
        )
        .unwrap();
    assert_eq!(
        manager.current().profile.security.file_access.workspaces["project"].mode,
        FsAccessMode::ReadOnly
    );
}

#[test]
fn defaults_follow_the_detailed_design() {
    let profile = Profile::from_yaml("default.yaml", "{}").unwrap();
    assert_eq!(profile.transport.bind.len(), 2);
    assert_eq!(profile.transport.api_prefix, "/api/v1");
    assert!(profile.transport.websocket && profile.transport.sse);
    assert_eq!(profile.runtime.turn_deadline_seconds, 1800);
    assert_eq!(profile.runtime.provider_call_deadline_seconds, 120);
    assert_eq!(profile.runtime.tool_call_deadline_seconds, 60);
    assert_eq!(profile.runtime.health_probe_deadline_seconds, 10);
    assert_eq!(profile.runtime.maintenance_drain_timeout_seconds, 60);
    assert_eq!(profile.runtime.plugin_health.window_seconds, 300);
    assert_eq!(profile.runtime.plugin_health.error_rate_percent, 5);
    assert_eq!(profile.runtime.plugin_health.p95_baseline_multiplier, 2);
    assert_eq!(profile.runtime.plugin_health.cooldown_seconds, 60);
    assert_eq!(profile.storage.sqlite_read_connections, 8);
    assert_eq!(profile.storage.snapshot_fact_threshold, 100);
    assert_eq!(profile.storage.snapshot_size_threshold_bytes, 10_485_760);
    assert_eq!(profile.session.queue_limit, 8);
    assert_eq!(profile.session.retention_days, 90);
    assert_eq!(profile.rate_limit.token_bucket_capacity, 20);
    assert_eq!(profile.rate_limit.token_bucket_refill_per_second, 5);
    assert_eq!(profile.backup.local_time, "03:00");
    assert_eq!(profile.backup.retention_days, 30);
}

#[test]
fn rejects_unknown_duplicate_and_invalid_fields_with_source_information() {
    let error = Profile::from_yaml("local.yaml", "runtime:\n  typo: 10").unwrap_err();
    let message = error.to_string();
    assert!(message.contains("local.yaml"));
    assert!(message.contains("runtime"));
    assert!(message.contains("typo"));
    assert!(Profile::from_yaml("local.yaml", "backup:\n  local_time: \"24:00\"").is_err());
    assert!(
        Profile::from_yaml("local.yaml", "session:\n  queue_limit: 5\n  queue_limit: 6",).is_err()
    );
    assert!(Profile::from_yaml("local.yaml", "undeclared: true").is_err());
}

#[test]
fn rejects_session_retention_outside_the_date_range_when_loading_a_profile() {
    let error =
        Profile::from_yaml("local.yaml", "session: { retention_days: 4294967295 }").unwrap_err();
    assert!(matches!(
        error,
        ConfigError::InvalidField {
            field: "session.retention_days",
            ..
        }
    ));
    let long = Profile::from_yaml("local.yaml", "session: { retention_days: 1000000 }").unwrap();
    assert_eq!(long.session.retention_days, 1_000_000);
}

#[test]
fn disallows_non_loopback_binding_and_safety_weakening() {
    assert!(Profile::from_yaml("local.yaml", "transport:\n  bind: [0.0.0.0]").is_err());
    assert!(
        Profile::from_yaml("local.yaml", "security:\n  require_signed_plugins: false").is_err()
    );
    assert!(
        Profile::from_yaml("local.yaml", "runtime:\n  tool_call_deadline_seconds: 61",).is_err()
    );

    let mut manager = ConfigManager::new();
    manager
        .apply(
            "deploy.yaml",
            "runtime:\n  tool_call_deadline_seconds: 30",
            UpdatePolicy::EraReplace,
        )
        .unwrap();
    let revision = manager.current().revision;
    let error = manager
        .apply(
            "workspace.yaml",
            "runtime:\n  tool_call_deadline_seconds: 40",
            UpdatePolicy::EraReplace,
        )
        .unwrap_err();
    assert!(matches!(error, ConfigError::WeakerSecurity { .. }));
    assert_eq!(manager.current().revision, revision);
}

#[test]
fn hot_update_is_atomic_and_active_turns_keep_their_snapshot() {
    let mut manager = ConfigManager::new();
    let pinned = manager.current();
    let denied = manager
        .apply(
            "mixed.yaml",
            "rate_limit:\n  token_bucket_capacity: 30\ntransport:\n  websocket: false",
            UpdatePolicy::HotUpdate,
        )
        .unwrap_err();
    assert!(matches!(denied, ConfigError::UpdateRequires { .. }));
    assert_eq!(manager.current().revision, pinned.revision);
    assert_eq!(
        manager.current().profile.rate_limit.token_bucket_capacity,
        20
    );

    let change = manager
        .apply(
            "rates.yaml",
            "rate_limit:\n  token_bucket_capacity: 30",
            UpdatePolicy::HotUpdate,
        )
        .unwrap();
    assert_eq!(change.fields[0].path, "rate_limit.token_bucket_capacity");
    assert_ne!(change.fields[0].old_digest, change.fields[0].new_digest);
    assert_eq!(change.snapshot.sources.last().unwrap().path, "rates.yaml");
    assert_eq!(change.snapshot.sources.last().unwrap().sha256.len(), 64);
    assert_eq!(
        change
            .snapshot
            .profile
            .rate_limit
            .token_bucket_refill_per_second,
        5
    );
    assert_eq!(pinned.profile.rate_limit.token_bucket_capacity, 20);
}

#[test]
fn rollback_creates_a_new_revision_and_rechecks_security() {
    let mut manager = ConfigManager::new();
    let initial = manager.current();
    let applied = manager
        .apply(
            "rates.yaml",
            "rate_limit:\n  token_bucket_capacity: 42",
            UpdatePolicy::HotUpdate,
        )
        .unwrap();
    let returned = manager.rollback(UpdatePolicy::HotUpdate).unwrap();
    assert_eq!(returned.snapshot.profile, initial.profile);
    assert!(returned.snapshot.revision > applied.snapshot.revision);

    manager
        .apply(
            "deploy.yaml",
            "runtime:\n  turn_deadline_seconds: 900",
            UpdatePolicy::EraReplace,
        )
        .unwrap();
    assert!(matches!(
        manager.rollback(UpdatePolicy::EraReplace),
        Err(ConfigError::WeakerSecurity { .. })
    ));
    assert_eq!(manager.current().profile.runtime.turn_deadline_seconds, 900);
}

#[test]
fn partial_overlays_do_not_reset_values_from_earlier_layers() {
    let mut manager = ConfigManager::new();
    manager
        .apply(
            "install.yaml",
            "session:\n  queue_limit: 6\n  retention_days: 120",
            UpdatePolicy::FiberUpdate,
        )
        .unwrap();
    manager
        .apply(
            "local.yaml",
            "session:\n  retention_days: 60",
            UpdatePolicy::FiberUpdate,
        )
        .unwrap();
    assert_eq!(manager.current().profile.session.queue_limit, 6);
    assert_eq!(manager.current().profile.session.retention_days, 60);
}

#[test]
fn prepared_changes_cannot_publish_over_a_newer_snapshot() {
    let mut manager = ConfigManager::new();
    let proposal = manager
        .prepare_apply(
            "rates.yaml",
            "rate_limit:\n  token_bucket_capacity: 30",
            UpdatePolicy::HotUpdate,
        )
        .unwrap();
    assert_eq!(
        proposal.snapshot().profile.rate_limit.token_bucket_capacity,
        30
    );
    assert_eq!(
        manager.current().profile.rate_limit.token_bucket_capacity,
        20
    );

    manager
        .apply(
            "other.yaml",
            "rate_limit:\n  token_bucket_capacity: 40",
            UpdatePolicy::HotUpdate,
        )
        .unwrap();
    assert!(matches!(
        manager.commit(proposal),
        Err(ConfigError::SnapshotChanged)
    ));
    assert_eq!(
        manager.current().profile.rate_limit.token_bucket_capacity,
        40
    );
}
