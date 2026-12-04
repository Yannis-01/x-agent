//! Runtime access filtering and ordering for model-facing tool schemas.
use tool_execution_contracts::{
    ToolInfo, ToolRegistryViewReference, ToolSchemaOrder, ToolSchemaProjection, ToolSchemaQuery,
    ToolSchemaSnapshot,
};

pub(super) fn project(
    view: ToolRegistryViewReference,
    view_version: u64,
    query: &ToolSchemaQuery,
    mut infos: Vec<ToolInfo>,
    cached: Option<&ToolSchemaProjection>,
) -> ToolSchemaSnapshot {
    for info in &mut infos {
        info.aliases
            .retain(|alias| query.access.permits(alias, &info.required_capabilities));
    }
    infos.retain(|info| {
        info.permits_requested(&info.schema.name, &query.access)
            && query.selection.as_ref().is_none_or(|names| {
                names
                    .iter()
                    .any(|name| info.permits_requested(name, &query.access))
            })
    });
    infos.sort_by(|left, right| {
        let order = match query.order {
            ToolSchemaOrder::Name => std::cmp::Ordering::Equal,
            ToolSchemaOrder::Registration => left.display_order.cmp(&right.display_order),
        };
        order.then_with(|| left.schema.name.cmp(&right.schema.name))
    });
    ToolSchemaSnapshot::from_ordered_infos(view, view_version, query.plan_version, infos, cached)
}

pub(super) fn refilter(
    snapshot: ToolSchemaSnapshot,
    query: &ToolSchemaQuery,
) -> ToolSchemaSnapshot {
    let view = snapshot.view().clone();
    let version = snapshot.view_version();
    let cached = snapshot.projection().clone();
    project(view, version, query, snapshot.into_infos(), Some(&cached))
}

#[cfg(test)]
#[path = "../../tests/unit/runtime/schema_projection.rs"]
mod tests;
