use super::{project, refilter};
use serde_json::json;
use std::{collections::BTreeSet, sync::Arc};
use tool_execution_contracts::*;
fn fixture() -> (ToolSchemaQuery, ToolInfo) {
    let authority = ToolAuthority::new();
    let scope = authority.root_scope();
    let access = ToolAccessPolicy::new(
        authority
            .caller("caller".into(), "session".into(), vec![])
            .unwrap(),
        scope.clone(),
        None,
        BTreeSet::new(),
    )
    .unwrap();
    let info = ToolInfo {
        scope,
        aliases: vec![],
        schema: ToolSchema {
            name: ToolName::new("example").unwrap(),
            description: "description".into(),
            input_schema: json!({"type":"object"}),
        },
        source: ToolSourceId::new("source").unwrap(),
        owner: ToolRegistrationOwner::new(),
        generation: 1,
        display_order: 0,
        required_capabilities: vec![],
        effect: Default::default(),
        subject_path: None,
    };
    (ToolSchemaQuery::new(access), info)
}
fn view() -> ToolRegistryViewReference {
    ToolRegistryViewReference::from_runtime_generation(Arc::new(()))
}

#[test]
fn shared_presentation_refilters_and_checks_schema_identity_before_reuse() {
    let (query, info) = fixture();
    let original = project(view(), 7, &query, vec![info.clone()], None);
    let refiltered = refilter(original.clone(), &query);
    assert!(std::ptr::eq(
        original.bytes().as_ptr(),
        refiltered.bytes().as_ptr()
    ));
    assert_eq!(original.view(), refiltered.view());
    let mut narrowed = query.clone();
    narrowed.selection = Some(BTreeSet::new());
    assert!(refilter(original.clone(), &narrowed).schemas().is_empty());
    let mut denied = query.clone();
    denied.access = ToolAccessPolicy::new(
        query.access.caller().clone(),
        query.access.scope().clone(),
        Some(BTreeSet::new()),
        BTreeSet::new(),
    )
    .unwrap();
    assert!(refilter(original.clone(), &denied).schemas().is_empty());
    let mut changed = info;
    changed.schema.description = "different".into();
    let reprojected = project(
        original.view().clone(),
        7,
        &query,
        vec![changed],
        Some(original.projection()),
    );
    assert_ne!(reprojected.bytes(), original.bytes());
    assert!(!std::ptr::eq(
        reprojected.bytes().as_ptr(),
        original.bytes().as_ptr()
    ));
}

#[test]
fn storage_charge_includes_json_schema_and_not_only_serialized_bytes() {
    let (query, mut info) = fixture();
    info.schema.input_schema = json!({"type":"object", "properties":{
        "a":{"type":"string", "enum":["long value", "another value"]},
        "b":{"type":"array", "items":{"type":"number"}}
    }});
    let snapshot = project(view(), 1, &query, vec![info], None);
    assert!(snapshot.projection().retained_bytes() > snapshot.bytes().len());
    assert_eq!(
        snapshot.projection().retained_bytes(),
        snapshot.clone().projection().retained_bytes()
    );
    let value: serde_json::Value = serde_json::from_slice(snapshot.bytes()).unwrap();
    assert_eq!(
        value[0]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["description".into(), "input_schema".into(), "name".into()])
    );
}

fn name(value: &str) -> ToolName {
    ToolName::new(value).unwrap()
}
fn definition() -> ToolDefinition {
    ToolDefinition::new(
        name("canonical"),
        "canonical schema",
        json!({"type":"object"}),
        vec![],
        None,
        Arc::new(|_| Box::pin(async { unreachable!() })),
        Arc::new(|_| unreachable!()),
    )
    .unwrap()
}

#[test]
fn alias_selection_is_canonical_only_and_does_not_expand_allow_or_deny_policy() {
    let authority = ToolAuthority::new();
    let scope = authority.root_scope();
    let caller = authority
        .caller("owner".into(), "session".into(), vec![])
        .unwrap();
    let def = definition().with_aliases(vec![name("alias")]).unwrap();
    let reg = ToolRegistration::new(scope.clone(), def.name.clone(), 1);
    let options = ToolRegistrationOptions::new(
        ToolRegistrationOwner::new(),
        ToolSourceId::new("source").unwrap(),
    );
    let info = def.info(&reg, &options, vec![name("alias")]);
    for (allow, deny, expected) in [
        (None, BTreeSet::new(), true),
        (
            Some(BTreeSet::from([name("alias")])),
            BTreeSet::new(),
            false,
        ),
        (
            Some(BTreeSet::from([name("canonical")])),
            BTreeSet::new(),
            false,
        ),
        (
            Some(BTreeSet::from([name("canonical"), name("alias")])),
            BTreeSet::new(),
            true,
        ),
        (None, BTreeSet::from([name("canonical")]), false),
        (None, BTreeSet::from([name("alias")]), false),
    ] {
        let access = ToolAccessPolicy::new(caller.clone(), scope.clone(), allow, deny).unwrap();
        assert_eq!(info.permits_requested(&name("alias"), &access), expected);
        let mut query = ToolSchemaQuery::new(access);
        query.selection = Some(BTreeSet::from([name("alias")]));
        let projected = project(
            ToolRegistryViewReference::from_runtime_generation(Arc::new(())),
            1,
            &query,
            vec![info.clone()],
            None,
        );
        assert_eq!(!projected.schemas().is_empty(), expected);
        if expected {
            assert_eq!(projected.schemas()[0].name, name("canonical"));
            let value: serde_json::Value = serde_json::from_slice(projected.bytes()).unwrap();
            assert!(value[0].get("aliases").is_none());
            assert_eq!(value[0]["name"], "canonical");
        }
    }
    let narrow = ToolSchemaQuery::new(
        ToolAccessPolicy::new(caller, scope, None, BTreeSet::from([name("alias")])).unwrap(),
    );
    let projected = project(
        ToolRegistryViewReference::from_runtime_generation(Arc::new(())),
        1,
        &narrow,
        vec![info],
        None,
    );
    assert_eq!(projected.schemas().len(), 1);
    assert!(projected.infos()[0].aliases.is_empty());
}
