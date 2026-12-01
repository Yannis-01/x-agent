//! Shared tree traversal and execution, independent of controller ownership.
use super::{ConfigNode, ConfigTreeError};
use crate::loader::{EntryMetadata, LiveGroupSpec, LiveLoader, LiveLocation, PreparedModule};

pub(in crate::loader) enum PreparedNode {
    Group(String, LiveLocation, bool),
    Plugin(
        String,
        LiveLocation,
        bool,
        PreparedModule,
        Box<EntryMetadata>,
    ),
}

/// One-shot apply keeps failed entries for inspection; reconciliation rejects
/// them so its caller can restore the previous unit.
pub(in crate::loader) enum ApplyFailure {
    Keep,
    Reject,
}

pub(in crate::loader) fn prepare_nodes(
    nodes: &[ConfigNode],
    location: LiveLocation,
    positioned_children: bool,
    prepare: &mut impl FnMut(&ConfigNode) -> Result<(PreparedModule, EntryMetadata), ConfigTreeError>,
) -> Result<Vec<PreparedNode>, ConfigTreeError> {
    let mut output = Vec::new();
    let mut pending: Vec<_> = nodes
        .iter()
        .rev()
        .map(|node| (node, location.clone()))
        .collect();
    while let Some((node, location)) = pending.pop() {
        match node {
            ConfigNode::Plugin { id, disabled, .. } => {
                let (module, metadata) = prepare(node)?;
                output.push(PreparedNode::Plugin(
                    id.clone(),
                    location,
                    !disabled,
                    module,
                    Box::new(metadata),
                ));
            }
            ConfigNode::Group {
                id,
                disabled,
                children,
            } => {
                output.push(PreparedNode::Group(id.clone(), location, *disabled));
                for (position, child) in children.iter().enumerate().rev() {
                    let location = LiveLocation::in_group(id.clone());
                    let location = if positioned_children {
                        location.at(position)
                    } else {
                        location
                    };
                    pending.push((child, location));
                }
            }
        }
    }
    Ok(output)
}

pub(in crate::loader) async fn install_nodes(
    live: &LiveLoader,
    prepared: Vec<PreparedNode>,
    apply_failure: ApplyFailure,
) -> Result<(), ConfigTreeError> {
    for node in prepared {
        match node {
            PreparedNode::Group(id, location, disabled) => {
                live.insert_group(location, id, LiveGroupSpec::new().disabled(disabled))
                    .await?;
            }
            PreparedNode::Plugin(id, location, enabled, prepared, metadata) => {
                let entry = prepared
                    .install(
                        &live.with_entry_metadata(*metadata),
                        location,
                        id.clone(),
                        enabled,
                    )
                    .await?;
                if matches!(apply_failure, ApplyFailure::Reject)
                    && entry
                        .fiber
                        .is_some_and(|fiber| fiber.state == crate::FiberState::Failed)
                {
                    return Err(ConfigTreeError::Invalid(format!(
                        "entry {id} failed to start"
                    )));
                }
            }
        }
    }
    Ok(())
}
