//! Group configuration is applied explicitly, without evaluating JavaScript.
use super::*;

type MapConfig<C> = dyn Fn(&Context, &C) -> Result<C, ResolveError> + Send + Sync;

pub struct GroupSpec<C> {
    disabled: bool,
    scoped: bool,
    placements: Vec<ServicePlacement>,
    maps: Vec<Arc<MapConfig<C>>>,
}
impl<C> Default for GroupSpec<C> {
    fn default() -> Self {
        Self {
            disabled: false,
            scoped: false,
            placements: Vec::new(),
            maps: Vec::new(),
        }
    }
}
impl<C> GroupSpec<C> {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
    /// One event scope shared by entries and nested groups, created per execution.
    pub fn scoped(mut self) -> Self {
        self.scoped = true;
        self
    }
    /// One realm shared by all entries in this group; nested placement can override it.
    pub fn place(mut self, placement: ServicePlacement) -> Self {
        self.placements.push(placement);
        self
    }
    /// Transform each entry's configuration, root to leaf, before resolving it.
    /// No Clone bound or user-defined equality is required for configuration values.
    pub fn map_config<F, E>(mut self, map: F) -> Self
    where
        F: Fn(&Context, &C) -> Result<C, E> + Send + Sync + 'static,
        E: Into<ResolveError>,
    {
        self.maps.push(Arc::new(move |context, config| {
            map(context, config).map_err(Into::into)
        }));
        self
    }
    fn validate(&self) -> Result<(), PlanError> {
        let mut names = HashSet::new();
        for placement in &self.placements {
            if !names.insert(placement.service_name) {
                return Err(PlanError::DuplicatePlacement(placement.service_name));
            }
        }
        Ok(())
    }
}

pub(super) struct BuilderGroup<C> {
    pub(super) parent: Option<usize>,
    pub(super) nodes: Vec<Node<C>>,
    spec: GroupSpec<C>,
}
impl<C> BuilderGroup<C> {
    pub(super) fn root() -> Self {
        Self {
            parent: None,
            nodes: Vec::new(),
            spec: GroupSpec::new(),
        }
    }
}
pub(super) struct PlanGroup<C> {
    parent: Option<usize>,
    spec: GroupSpec<C>,
}
impl<C> From<BuilderGroup<C>> for PlanGroup<C> {
    fn from(group: BuilderGroup<C>) -> Self {
        Self {
            parent: group.parent,
            spec: group.spec,
        }
    }
}

/// The imported builder is consumed. Its old IDs never become valid in the new builder.
/// Use these mappings to keep referring to its entries and groups.
pub struct IncludedPlan {
    root: EntryGroup,
    entries: Vec<(EntryId, EntryId)>,
    groups: Vec<(EntryGroup, EntryGroup)>,
}
impl IncludedPlan {
    pub fn root(&self) -> EntryGroup {
        self.root
    }
    pub fn entry(&self, original: EntryId) -> Option<EntryId> {
        self.entries
            .iter()
            .find_map(|(old, new)| (*old == original).then_some(*new))
    }
    pub fn group(&self, original: EntryGroup) -> Option<EntryGroup> {
        self.groups
            .iter()
            .find_map(|(old, new)| (*old == original).then_some(*new))
    }
}

impl<C> LoadPlanBuilder<C> {
    pub fn add_group_with(
        &mut self,
        parent: EntryGroup,
        spec: GroupSpec<C>,
    ) -> Result<EntryGroup, PlanError> {
        self.validate_group(parent)?;
        spec.validate()?;
        let group = EntryGroup(self.identity, self.groups.len());
        self.groups.push(BuilderGroup {
            parent: Some(parent.1),
            nodes: Vec::new(),
            spec,
        });
        self.groups[parent.1].nodes.push(Node::Group(group));
        Ok(group)
    }

    /// Replace one group's options before building the immutable plan.
    pub fn set_group(&mut self, group: EntryGroup, spec: GroupSpec<C>) -> Result<(), PlanError> {
        self.validate_group(group)?;
        spec.validate()?;
        self.groups[group.1].spec = spec;
        Ok(())
    }

    /// Insert an entire builder as one child group at the current tree position.
    /// This composes typed plans; file parsing and module resolution remain host work.
    pub fn include(
        &mut self,
        parent: EntryGroup,
        other: LoadPlanBuilder<C>,
    ) -> Result<IncludedPlan, PlanError> {
        self.validate_group(parent)?;
        let offset = self.groups.len();
        let group_id = |index| EntryGroup(self.identity, offset + index);
        let mut included = IncludedPlan {
            root: group_id(0),
            entries: Vec::new(),
            groups: Vec::new(),
        };
        self.groups[parent.1].nodes.push(Node::Group(included.root));
        for (index, mut group) in other.groups.into_iter().enumerate() {
            included
                .groups
                .push((EntryGroup(other.identity, index), group_id(index)));
            group.parent = Some(group.parent.map_or(parent.1, |index| offset + index));
            for node in &mut group.nodes {
                match node {
                    Node::Group(group) => *group = group_id(group.1),
                    Node::Entry(entry) => {
                        let id = EntryId(self.identity, self.next_entry);
                        self.next_entry = self
                            .next_entry
                            .checked_add(1)
                            .expect("load entry identity exhausted");
                        included.entries.push((entry.id, id));
                        entry.id = id;
                        entry.group = group_id(index);
                    }
                }
            }
            self.groups.push(group);
        }
        Ok(included)
    }
}

pub(super) enum GroupView {
    Disabled,
    Ready(Context),
    Failed(EntryGroup, Arc<ServiceRealmError>),
}

impl<C> LoadPlan<C> {
    pub(super) fn group_views(&self, context: &Context) -> Vec<GroupView> {
        let mut views = Vec::with_capacity(self.groups.len());
        for (index, group) in self.groups.iter().enumerate() {
            let base = match group.parent.map(|parent| &views[parent]) {
                Some(GroupView::Disabled) => {
                    views.push(GroupView::Disabled);
                    continue;
                }
                Some(GroupView::Failed(id, error)) => {
                    views.push(GroupView::Failed(*id, error.clone()));
                    continue;
                }
                Some(GroupView::Ready(context)) => context,
                None => context,
            };
            if group.spec.disabled {
                views.push(GroupView::Disabled);
                continue;
            }
            let mut context = if group.spec.scoped {
                base.with_child_event_scope()
            } else {
                base.clone()
            };
            let mut failed = None;
            for placement in &group.spec.placements {
                match (placement.apply)(context.clone()) {
                    Ok(next) => context = next,
                    Err(error) => {
                        failed = Some(error);
                        break;
                    }
                }
            }
            views.push(match failed {
                Some(error) => GroupView::Failed(EntryGroup(self.identity, index), Arc::new(error)),
                None => GroupView::Ready(context),
            });
        }
        views
    }

    pub(super) async fn mount_group_entry(
        &self,
        entry: &LoadEntry<C>,
        views: &[GroupView],
        parent: Option<&PluginRunContext>,
        resolve: &mut impl FnMut(&LoadEntry<C>) -> Result<PreparedLoad, ResolveError>,
    ) -> Result<Option<FiberHandle>, LoadError> {
        let context = match &views[entry.group.1] {
            GroupView::Disabled => return Ok(None),
            GroupView::Failed(group, source) => {
                return Err(LoadError::GroupPlacement {
                    group: *group,
                    source: source.clone(),
                });
            }
            GroupView::Ready(context) => context,
        };
        let mut ancestors = Vec::new();
        let mut group = Some(entry.group.1);
        while let Some(index) = group {
            ancestors.push(index);
            group = self.groups[index].parent;
        }
        let mut config = None;
        for index in ancestors.into_iter().rev() {
            for map in &self.groups[index].spec.maps {
                let GroupView::Ready(view) = &views[index] else {
                    unreachable!("enabled ancestor")
                };
                config = Some(
                    panic_boundary::run(|| {
                        map(view, config.as_ref().unwrap_or(&entry.spec.config))
                    })
                    .map_err(|_| LoadError::GroupConfigPanicked {
                        group: EntryGroup(self.identity, index),
                    })?
                    .map_err(|source| LoadError::GroupConfig {
                        group: EntryGroup(self.identity, index),
                        source,
                    })?,
                );
            }
        }
        if let Some(config) = config {
            let mapped = LoadEntry {
                id: entry.id,
                group: entry.group,
                spec: EntrySpec {
                    plugin_key: entry.spec.plugin_key.clone(),
                    config,
                    disabled: false,
                    dependencies: entry.spec.dependencies.clone(),
                    placements: entry.spec.placements.clone(),
                },
            };
            Self::mount(&mapped, context, parent, resolve)
                .await
                .map(Some)
        } else {
            Self::mount(entry, context, parent, resolve).await.map(Some)
        }
    }
}
