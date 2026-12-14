use super::{WorkerDependencyRole, optional_dependency_diagnostic, summarize};
use codeagent_plugin_extension_management::{
    PluginIdentity, PluginLoad, ServiceBinding, ServiceGap, ServiceSource,
};
use serde_json::json;

#[test]
fn worker_dependency_status_exposes_only_aggregate_counts() {
    let mut plan = PluginLoad {
        plugin: PluginIdentity::new("private.worker", "1.0.0"),
        bindings: vec![ServiceBinding {
            name: "private.bound".into(),
            version: "2.0.0".into(),
            source: ServiceSource::Plugin(PluginIdentity::new("private.provider", "3.0.0")),
        }],
        unavailable_optional_services: Vec::new(),
    };
    assert!(optional_dependency_diagnostic(&plan, WorkerDependencyRole::Control).is_none());
    assert_eq!(
        serde_json::to_value(summarize(&plan)).unwrap(),
        json!({"state": "satisfied", "bound_services": 1, "missing_optional_services": 0}),
    );

    plan.unavailable_optional_services = vec![
        ServiceGap {
            name: "private.absent".into(),
            version_range: "^4".into(),
            available_versions: vec![],
        },
        ServiceGap {
            name: "private.incompatible".into(),
            version_range: "^5".into(),
            available_versions: vec!["6.0.0".into(), "7.0.0".into()],
        },
    ];
    assert!(optional_dependency_diagnostic(&plan, WorkerDependencyRole::Control).is_some());
    assert_eq!(
        serde_json::to_value(summarize(&plan)).unwrap(),
        json!({"state": "degraded", "bound_services": 1, "missing_optional_services": 2}),
    );
}
