use core_assembly::{AssemblyPlan, Batch, PlanEntry, PlanError};
use core_contracts::PluginId;

fn ids(plan: &AssemblyPlan) -> Vec<String> {
    plan.order()
        .expect("plan should order")
        .into_iter()
        .map(|id| id.to_string())
        .collect()
}

#[test]
fn empty_plan_is_valid_and_orders_to_nothing() {
    let plan = AssemblyPlan::default();

    assert!(plan.entries().is_empty());
    assert_eq!(plan.validate(), Ok(()));
    assert_eq!(plan.order(), Ok(Vec::new()));
}

#[test]
fn plan_entry_builder_collects_services() {
    let entry = PlanEntry::new("plugin", Batch::Domain)
        .provides("first-service")
        .provides("second-service")
        .requires("storage")
        .optional("telemetry");

    assert_eq!(entry.plugin_id, PluginId::from("plugin"));
    assert_eq!(entry.batch, Batch::Domain);
    assert_eq!(entry.provides, vec!["first-service", "second-service"]);
    assert_eq!(entry.requires, vec!["storage"]);
    assert_eq!(entry.optional, vec!["telemetry"]);
}

#[test]
fn independent_entries_keep_input_order() {
    let mut plan = AssemblyPlan::default();
    for plugin_id in ["first", "second", "third"] {
        plan.push(PlanEntry::new(plugin_id, Batch::Domain));
    }

    assert_eq!(ids(&plan), vec!["first", "second", "third"]);
}

#[test]
fn provider_precedes_consumer_even_when_declared_later() {
    let mut plan = AssemblyPlan::default();
    plan.push(PlanEntry::new("consumer", Batch::Orchestration).requires("storage"));
    plan.push(PlanEntry::new("provider", Batch::Infrastructure).provides("storage"));

    assert_eq!(ids(&plan), vec!["provider", "consumer"]);
}

#[test]
fn input_order_is_preserved_when_it_already_satisfies_dependencies() {
    // 独立条目与有依赖的条目在输入里交错；按层级分组会把独立条目全部提前。
    let mut plan = AssemblyPlan::default();
    plan.push(PlanEntry::new("independent-first", Batch::Domain));
    plan.push(PlanEntry::new("provider", Batch::Domain).provides("storage"));
    plan.push(PlanEntry::new("consumer", Batch::Domain).requires("storage"));
    plan.push(PlanEntry::new("independent-last", Batch::Domain));

    assert_eq!(
        ids(&plan),
        vec!["independent-first", "provider", "consumer", "independent-last"]
    );
}

#[test]
fn optional_dependency_orders_present_provider_first() {
    let mut plan = AssemblyPlan::default();
    plan.push(PlanEntry::new("consumer", Batch::Domain).optional("telemetry"));
    plan.push(PlanEntry::new("provider", Batch::Domain).provides("telemetry"));

    assert_eq!(ids(&plan), vec!["provider", "consumer"]);
}

#[test]
fn optional_dependency_without_provider_is_not_an_error() {
    let mut plan = AssemblyPlan::default();
    plan.push(PlanEntry::new("consumer", Batch::Domain).optional("absent"));

    assert_eq!(plan.validate(), Ok(()));
    assert_eq!(ids(&plan), vec!["consumer"]);
}

#[test]
fn missing_provider_is_reported_with_service_and_plugin() {
    let mut plan = AssemblyPlan::default();
    plan.push(PlanEntry::new("consumer", Batch::Domain).requires("storage"));

    match plan.validate() {
        Err(PlanError::MissingProvider { plugin_id, service }) => {
            assert_eq!(plugin_id, PluginId::from("consumer"));
            assert_eq!(service, "storage");
        }
        other => panic!("unexpected result: {other:?}"),
    }
}

#[test]
fn duplicate_plugin_id_is_reported_with_both_positions() {
    let mut plan = AssemblyPlan::default();
    plan.push(PlanEntry::new("plugin", Batch::Infrastructure));
    plan.push(PlanEntry::new("plugin", Batch::Domain));

    match plan.validate() {
        Err(PlanError::DuplicatePluginId {
            plugin_id,
            first_index,
            second_index,
        }) => {
            assert_eq!(plugin_id, PluginId::from("plugin"));
            assert_eq!((first_index, second_index), (0, 1));
        }
        other => panic!("unexpected result: {other:?}"),
    }
}

#[test]
fn empty_plugin_id_is_reported_with_index() {
    let mut plan = AssemblyPlan::default();
    plan.push(PlanEntry::new("plugin", Batch::Infrastructure));
    plan.push(PlanEntry::new("", Batch::Domain));

    match plan.validate() {
        Err(PlanError::EmptyPluginId { index }) => assert_eq!(index, 1),
        other => panic!("unexpected result: {other:?}"),
    }
}

#[test]
fn dependency_cycle_is_reported_with_involved_plugins() {
    let mut plan = AssemblyPlan::default();
    plan.push(
        PlanEntry::new("first", Batch::Domain)
            .provides("first-service")
            .requires("second-service"),
    );
    plan.push(
        PlanEntry::new("second", Batch::Domain)
            .provides("second-service")
            .requires("first-service"),
    );

    match plan.order() {
        Err(PlanError::DependencyCycle { plugin_ids }) => assert_eq!(
            plugin_ids,
            vec![PluginId::from("first"), PluginId::from("second")]
        ),
        other => panic!("unexpected result: {other:?}"),
    }
}

#[test]
fn appended_entries_join_the_order() {
    let mut plan = AssemblyPlan::default();
    plan.push(PlanEntry::new("other", Batch::Domain));
    assert_eq!(ids(&plan), vec!["other"]);

    plan.push(PlanEntry::new("consumer", Batch::Orchestration).requires("storage"));
    plan.push(PlanEntry::new("provider", Batch::Infrastructure).provides("storage"));

    assert_eq!(ids(&plan), vec!["other", "provider", "consumer"]);
}

#[test]
fn entries_and_into_entries_expose_the_plan() {
    let mut plan = AssemblyPlan::default();
    plan.push(PlanEntry::new("plugin", Batch::Domain).provides("service"));

    assert_eq!(plan.entries().len(), 1);
    assert_eq!(plan.entries()[0].plugin_id, PluginId::from("plugin"));

    let entries = plan.into_entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].provides, vec!["service"]);
}
