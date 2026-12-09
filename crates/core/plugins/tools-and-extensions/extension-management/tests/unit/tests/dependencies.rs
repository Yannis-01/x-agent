//! 装配顺序、版本约束、候选就绪和失败诊断的回归测试。

use super::*;
use crate::PluginManifestExt as _;

fn plugin(id: &str, version: &str, service: &str, major: u32) -> VerifiedPlugin {
    let mut manifest = PluginManifest::from_yaml(&manifest_yaml(&"0".repeat(64))).unwrap();
    manifest.plugin_id = id.to_owned();
    manifest.plugin_version = version.to_owned();
    manifest.capabilities[0].name = service.to_owned();
    manifest.capabilities[0].service_version = major;
    VerifiedPlugin {
        artifact_sha256: manifest.artifact_sha256.clone(),
        manifest,
    }
}

fn service(name: &str, range: &str) -> ServiceRequirement {
    ServiceRequirement {
        name: name.into(),
        version_range: range.into(),
    }
}

#[test]
fn plan_orders_providers_first_and_reports_optional_gaps() {
    let mut router = PluginRouter::default();
    router.register_builtin_service("Clock", "1.1.0").unwrap();
    let mut consumer = plugin("consumer", "1.0.0", "Search", 1);
    consumer.manifest.required_services = vec![
        service("MemoryStore", ">=1.0 <2.0"),
        service("Clock", ">= 1.0.0, < 2.0"),
    ];
    consumer.manifest.optional_services = vec![service("IndexStore", "^1")];
    router.register(consumer).unwrap();
    router
        .register(plugin("provider", "1.0.0", "MemoryStore", 1))
        .unwrap();
    let input = LoadRequest::new([
        PluginIdentity::new("consumer", "1.0.0"),
        PluginIdentity::new("provider", "1.0.0"),
    ]);
    let plan = router.resolve_dependencies(&input).unwrap();
    assert_eq!(
        plan.entries()
            .iter()
            .map(|entry| entry.plugin.plugin_id.as_str())
            .collect::<Vec<_>>(),
        ["provider", "consumer"]
    );
    let consumer = &plan.entries()[1];
    assert!(consumer.is_degraded());
    assert_eq!(consumer.unavailable_optional_services[0].name, "IndexStore");
    assert_eq!(consumer.bindings[0].source, ServiceSource::Builtin);
    assert_eq!(
        consumer.bindings[1].source,
        ServiceSource::Plugin(PluginIdentity::new("provider", "1.0.0"))
    );
    assert_eq!(
        router.start_from_plan(&plan, &consumer.plugin),
        Err(RouteError::DependencyNotReady("MemoryStore".into()))
    );
    router
        .start_from_plan(&plan, &plan.entries()[0].plugin)
        .unwrap();
    router.confirm_ready("provider", "1.0.0").unwrap();
    router.start_from_plan(&plan, &consumer.plugin).unwrap();
    router.confirm_ready("consumer", "1.0.0").unwrap();
    router.promote_plan(&plan).unwrap();
    assert_eq!(router.routed_version("consumer").unwrap(), "1.0.0");
    assert!(
        router
            .load_entry("consumer", "1.0.0")
            .unwrap()
            .is_degraded()
    );
}

#[test]
fn missing_or_incompatible_required_service_blocks_start() {
    let mut router = PluginRouter::default();
    let mut consumer = plugin("consumer", "1.0.0", "Search", 1);
    consumer.manifest.required_services = vec![service("MemoryStore", ">=1.0 <2.0")];
    router.register(consumer).unwrap();
    let plan_input = LoadRequest::new([PluginIdentity::new("consumer", "1.0.0")]);
    assert!(matches!(
        router.resolve_dependencies(&plan_input),
        Err(DependencyError::MissingRequired { available_versions, .. }) if available_versions.is_empty()
    ));
    router
        .register_builtin_service("MemoryStore", "2.0.0")
        .unwrap();
    assert!(matches!(
        router.start("consumer", "1.0.0"),
        Err(RouteError::Dependencies(DependencyError::MissingRequired { available_versions, .. }))
            if available_versions == ["2.0.0"]
    ));
}

#[test]
fn cycles_and_declared_conflicts_cannot_form_a_load_plan() {
    let mut router = PluginRouter::default();
    let mut a = plugin("a", "1.0.0", "A", 1);
    a.manifest.required_services = vec![service("B", "^1")];
    let mut b = plugin("b", "1.0.0", "B", 1);
    b.manifest.required_services = vec![service("A", "^1")];
    router.register(a).unwrap();
    router.register(b).unwrap();
    let selected = LoadRequest::new([
        PluginIdentity::new("b", "1.0.0"),
        PluginIdentity::new("a", "1.0.0"),
    ]);
    assert_eq!(
        router.resolve_dependencies(&selected),
        Err(DependencyError::Cycle {
            blocked: vec![
                PluginIdentity::new("a", "1.0.0"),
                PluginIdentity::new("b", "1.0.0")
            ],
        })
    );

    let mut router = PluginRouter::default();
    let mut a = plugin("a", "1.0.0", "A", 1);
    a.manifest.conflicts.push("b".into());
    router.register(a).unwrap();
    router.register(plugin("b", "1.0.0", "B", 1)).unwrap();
    assert!(matches!(
        router.resolve_dependencies(&selected),
        Err(DependencyError::Conflict { .. })
    ));
}

#[test]
fn manifest_rejects_bad_ranges_and_duplicate_declarations() {
    let mut candidate = plugin("example.tool", "1.0.0", "Search", 1);
    candidate.manifest.required_services = vec![service("MemoryStore", ">=nonsense")];
    assert!(matches!(
        candidate.manifest.validate(),
        Err(ManifestError::InvalidVersionRange { .. })
    ));
    candidate.manifest.required_services = vec![service("MemoryStore", "^1")];
    candidate.manifest.optional_services = vec![service("MemoryStore", "^2")];
    assert!(matches!(
        candidate.manifest.validate(),
        Err(ManifestError::DuplicateServiceRequirement(_))
    ));
}

#[test]
fn dependent_versions_switch_and_roll_back_as_a_group_while_turns_keep_pins() {
    let mut router = PluginRouter::default();
    for (version, major, range) in [("1.0.0", 1, "^1"), ("2.0.0", 2, "^2")] {
        let mut consumer = plugin("consumer", version, "Search", major);
        consumer.manifest.required_services = vec![service("MemoryStore", range)];
        router.register(consumer).unwrap();
        router
            .register(plugin("provider", version, "MemoryStore", major))
            .unwrap();
        if major == 2 {
            assert!(matches!(
                router.start("provider", version),
                Err(RouteError::Dependencies(
                    DependencyError::MissingRequired { .. }
                ))
            ));
        }
        let selection = LoadRequest::new([
            PluginIdentity::new("provider", version),
            PluginIdentity::new("consumer", version),
        ]);
        let load = router.resolve_dependencies(&selection).unwrap();
        let provider = &load.entries()[0].plugin;
        let consumer = &load.entries()[1].plugin;
        router.start_from_plan(&load, provider).unwrap();
        router.confirm_ready(&provider.plugin_id, version).unwrap();
        assert_eq!(router.promote_plan(&load), Err(RouteError::InvalidState));
        assert_ne!(router.routed_version("provider"), Ok(version));
        router.start_from_plan(&load, consumer).unwrap();
        router.confirm_ready(&consumer.plugin_id, version).unwrap();
        router.promote_plan(&load).unwrap();

        let pins = router.pin_turn(version, &["consumer"]).unwrap();
        assert_eq!(pins.get("consumer").unwrap(), version);
        assert_eq!(pins.get("provider").unwrap(), version);
    }

    let current = LoadRequest::new([
        PluginIdentity::new("consumer", "2.0.0"),
        PluginIdentity::new("provider", "2.0.0"),
    ]);
    assert!(router.rollback("provider", "2.0.0").is_err());
    assert_eq!(router.rollback_plan(&current).unwrap().len(), 2);
    let restored = router.pin_turn("new-turn", &["consumer"]).unwrap();
    assert_eq!(restored.get("consumer").unwrap(), "1.0.0");
    assert_eq!(restored.get("provider").unwrap(), "1.0.0");
    assert_eq!(
        router.turn_pins("2.0.0").unwrap().get("provider").unwrap(),
        "2.0.0"
    );
    assert_eq!(
        router.complete_drain("provider", "2.0.0"),
        Err(RouteError::DrainInProgress)
    );
}

#[test]
fn withdrawn_worker_removes_transitive_dependent_routes_and_preserves_existing_pins() {
    let mut router = PluginRouter::default();
    let version = "1.0.0";
    let mut consumer = plugin("consumer", version, "Search", 1);
    consumer.manifest.required_services = vec![service("MemoryStore", "^1")];
    let mut top = plugin("top", version, "Ranking", 1);
    top.manifest.required_services = vec![service("Search", "^1")];
    for registered in [
        plugin("provider", version, "MemoryStore", 1),
        consumer,
        top,
        plugin("unrelated", version, "Unrelated", 1),
    ] {
        router.register(registered).unwrap();
    }
    let mut provider = None;
    for id in ["provider", "consumer", "top", "unrelated"] {
        let attempt = router.start_candidate(id, version).unwrap();
        router.confirm_candidate_ready(&attempt).unwrap();
        router.promote(id, version).unwrap();
        if id == "provider" {
            provider = Some(attempt);
        }
    }
    let pins = router.pin_turn("before-loss", &["top"]).unwrap();
    router.withdraw_running_attempt(&provider.unwrap()).unwrap();
    for id in ["provider", "consumer", "top"] {
        assert_eq!(router.routed_version(id), Err(RouteError::NoRoutedVersion));
    }
    assert_eq!(router.turn_pins("before-loss"), Some(&pins));
    assert_eq!(router.routed_version("unrelated"), Ok(version));
    router
        .register(plugin("unrelated", "1.1.0", "Unrelated", 1))
        .unwrap();
    router.start("unrelated", "1.1.0").unwrap();
}

#[test]
fn revoked_provider_blocks_pins_and_readiness_but_keeps_existing_turns() {
    let mut router = PluginRouter::default();
    let mut consumer = plugin("consumer", "1.0.0", "Search", 1);
    consumer.manifest.required_services = vec![service("MemoryStore", "^1")];
    router.register(consumer).unwrap();
    router
        .register(plugin("provider", "1.0.0", "MemoryStore", 1))
        .unwrap();
    for plugin in ["provider", "consumer"] {
        router.start(plugin, "1.0.0").unwrap();
        router.confirm_ready(plugin, "1.0.0").unwrap();
        router.promote(plugin, "1.0.0").unwrap();
    }
    let mut replacement = plugin("consumer", "2.0.0", "Search", 1);
    replacement.manifest.required_services = vec![service("MemoryStore", "^1")];
    router.register(replacement).unwrap();
    let attempt = router.start_candidate("consumer", "2.0.0").unwrap();
    router.pin_turn("old", &["consumer"]).unwrap();
    router.revoke("provider", "1.0.0").unwrap();
    assert_eq!(
        router.confirm_candidate_ready(&attempt),
        Err(RouteError::DependencyNotReady("MemoryStore".into()))
    );
    assert_eq!(
        router.pin_turn("new", &["consumer"]),
        Err(RouteError::DependencyNotReady("MemoryStore".into()))
    );
    assert!(router.turn_pins("new").is_none());
    assert_eq!(
        router.turn_pins("old").unwrap().get("provider").unwrap(),
        "1.0.0"
    );
    router.fail_candidate(&attempt).unwrap();
}

#[test]
fn ambiguity_and_duplicate_candidate_versions_fail_before_start() {
    let mut router = PluginRouter::default();
    let mut consumer = plugin("consumer", "1.0.0", "Search", 1);
    consumer.manifest.required_services = vec![service("MemoryStore", "^1")];
    router.register(consumer).unwrap();
    router
        .register_builtin_service("MemoryStore", "1.0.0")
        .unwrap();
    for version in ["1.0.0", "1.1.0"] {
        router
            .register(plugin("provider", version, "MemoryStore", 1))
            .unwrap();
    }
    let duplicate = LoadRequest::new([
        PluginIdentity::new("provider", "1.0.0"),
        PluginIdentity::new("provider", "1.1.0"),
    ]);
    assert_eq!(
        router.resolve_dependencies(&duplicate),
        Err(DependencyError::DuplicateSelection("provider".into()))
    );
    let ambiguous = LoadRequest::new([
        PluginIdentity::new("consumer", "1.0.0"),
        PluginIdentity::new("provider", "1.0.0"),
    ]);
    assert!(matches!(
        router.resolve_dependencies(&ambiguous),
        Err(DependencyError::AmbiguousService { providers, .. }) if providers.len() == 2
    ));
}

#[test]
fn catalog_rejects_incompatible_host_platform_or_protocol_before_registration() {
    let host = HostCompatibility::new("1.4.0", "windows-x86_64", "codeagent.v1.worker").unwrap();
    let mut router = PluginRouter::with_host_compatibility(host);
    let mut candidate = plugin("example.tool", "1.0.0", "Search", 1);
    candidate.manifest.target_platforms = vec!["linux-aarch64".into()];
    assert!(matches!(
        router.register(candidate.clone()),
        Err(RouteError::IncompatibleHost(
            HostCompatibilityError::TargetPlatform { .. }
        ))
    ));
    candidate.manifest.target_platforms = vec!["windows-x86_64".into()];
    candidate.manifest.host_api_range = ">=2 <3".into();
    assert!(matches!(
        router.register(candidate.clone()),
        Err(RouteError::IncompatibleHost(
            HostCompatibilityError::HostApi { .. }
        ))
    ));
    candidate.manifest.host_api_range = ">=1 <2".into();
    candidate.manifest.protocol_version = "codeagent.v2.worker".into();
    assert!(matches!(
        router.register(candidate.clone()),
        Err(RouteError::IncompatibleHost(
            HostCompatibilityError::Protocol { .. }
        ))
    ));
    candidate.manifest.protocol_version = "codeagent.v1.worker".into();
    router.register(candidate).unwrap();
}

#[test]
fn caller_cannot_declare_privileged_builtin_capability_in_dynamic_manifest() {
    let mut candidate = plugin("sandboxed", "1.0.0", "Search", 1);
    candidate.manifest.capabilities[0].capability_type = "policy".into();
    assert!(matches!(
        candidate.manifest.validate(),
        Err(ManifestError::UnsupportedDynamicCapability(_))
    ));
    candidate.manifest.capabilities[0].capability_type = "tool".into();
    candidate.manifest.capabilities[0].name = "SessionStore".into();
    assert!(matches!(
        candidate.manifest.validate(),
        Err(ManifestError::ReservedService(_))
    ));
}
