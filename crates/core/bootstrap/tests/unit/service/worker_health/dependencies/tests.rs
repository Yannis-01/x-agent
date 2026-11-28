use super::*;
use codeagent_plugin_extension_management::{PluginIdentity, ServiceGap};

#[test]
fn optional_dependency_diagnostic_distinguishes_absence_and_version_mismatch() {
    let mut load = PluginLoad {
        plugin: PluginIdentity::new("private.example", "1.0.0"),
        bindings: Vec::new(),
        unavailable_optional_services: Vec::new(),
    };
    assert!(
        OptionalDependencyDiagnostic::from_load(&load, WorkerDependencyRole::Control).is_none()
    );
    load.unavailable_optional_services = vec![
        ServiceGap {
            name: "private/name".into(),
            version_range: "^1".into(),
            available_versions: Vec::new(),
        },
        ServiceGap {
            name: "private.compatibility".into(),
            version_range: "^2".into(),
            available_versions: vec!["1.0.0".into(), "3.0.0".into()],
        },
    ];
    let diagnostic =
        OptionalDependencyDiagnostic::from_load(&load, WorkerDependencyRole::MemoryRanker).unwrap();
    assert_eq!(diagnostic.role.label(), "memory_ranker");
    assert_eq!(diagnostic.unavailable_provider_count, 1);
    assert_eq!(diagnostic.incompatible_version_count, 1);
}
