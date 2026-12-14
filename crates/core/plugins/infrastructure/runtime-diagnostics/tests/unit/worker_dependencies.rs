use super::*;

#[test]
fn optional_dependency_diagnostic_distinguishes_absence_and_version_mismatch() {
    assert!(OptionalDependencyDiagnostic::from_provider_availability(
        WorkerDependencyRole::Control, [],
    ).is_none());
    let diagnostic = OptionalDependencyDiagnostic::from_provider_availability(
        WorkerDependencyRole::MemoryRanker,
        [false, true],
    )
    .unwrap();
    assert_eq!(diagnostic.role.label(), "memory_ranker");
    assert_eq!(diagnostic.unavailable_provider_count, 1);
    assert_eq!(diagnostic.incompatible_version_count, 1);
}

#[test]
fn dependency_summary_preserves_wire_fields_and_saturates_counts() {
    let satisfied = PluginDependencies::from_counts(2, 0);
    assert!(!satisfied.is_degraded());
    assert_eq!(
        serde_json::to_value(satisfied).unwrap(),
        serde_json::json!({
            "state": "satisfied", "bound_services": 2, "missing_optional_services": 0,
        })
    );
    let degraded = PluginDependencies::from_counts(usize::MAX, usize::MAX);
    assert!(degraded.is_degraded());
    assert_eq!(
        serde_json::to_value(degraded).unwrap(),
        serde_json::json!({
            "state": "degraded", "bound_services": u32::MAX, "missing_optional_services": u32::MAX,
        })
    );
}
