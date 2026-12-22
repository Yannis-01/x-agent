//! 同一模型注册表供候选查询、选择验证和绑定后的调用使用。

use agent_model_inference_support::observation::Truncation;
use cac_llm_contracts::events::envelope;
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::{
    CallContext, ErrorCategory, KernelModelRequest, ModelAdapter, ModelAdapterIdentity,
    ModelCapabilities, ModelChunk, ModelChunkStream, ModelFailure, ModelProviderInfo, ModelRef,
    ModelReply, ModelRole, ModelRouteScope, TextProviderIdentity,
};
use futures_util::{StreamExt, stream};
use model_access_contracts::inference::CallPurpose;
use model_access_contracts::services::{
    AdapterHandle, AdapterLease, AdapterRegistration, BoundModelRoute, BoundRouteBackend,
    ModelBackend, ModelFuture, ModelProviderService, ModelRuntimeBackend, ScopedAdapterHandle,
    ScopedAdapterLease,
};
use model_access_contracts::{ModelSelectionCatalog, ModelSelectionCommit, ModelSelectionError};
use model_providers_contracts::events::{
    CatalogModelUpdated, CatalogModelUpdatedEvent, CatalogUpdated, CatalogUpdatedEvent,
};
use model_selection_contracts::services::CatalogRefreshActivity;
use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU32,
    sync::{
        Arc, RwLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use crate::call_log::CallLog;

type ProviderRegistry = RwLock<RegistryState>;

enum CatalogChange {
    Refresh(CatalogUpdated),
    Model(CatalogModelUpdated),
}

struct RegistryState {
    active: bool,
    providers: BTreeMap<String, Arc<Registration>>,
    scoped: BTreeMap<ModelRouteScope, ScopedLayer>,
    deployment_default: DeploymentDefault,
    startup_default: ModelRef,
    catalog_revision: u64,
    events: Option<PluginRunContext>,
}

enum DeploymentDefault {
    Startup,
    Published(Option<ModelRef>),
}

/// 同层各租约独立发布，只有实际登记的 provider ID 互斥。屏蔽列表只作用于下层。
#[derive(Default)]
struct ScopedLayer {
    snapshots: Vec<ScopedRegistrations>,
}

impl ScopedLayer {
    fn owner_index(&self, owner: &Arc<()>) -> Option<usize> {
        self.snapshots
            .iter()
            .position(|snapshot| Arc::ptr_eq(&snapshot.owner, owner))
    }

    fn check_conflicts(&self, pending: &ScopedRegistrations) -> Result<(), ErrorCategory> {
        if self.snapshots.iter().any(|other| {
            !Arc::ptr_eq(&other.owner, &pending.owner)
                && pending
                    .providers
                    .keys()
                    .any(|id| other.providers.contains_key(id))
        }) {
            return Err(ErrorCategory::Conflict);
        }
        Ok(())
    }
}

struct ScopedRegistrations {
    providers: BTreeMap<String, Arc<Registration>>,
    masks: BTreeSet<String>,
    owner: Arc<()>,
}

impl RegistryState {
    fn catalog_view(&self, scope: Option<&ModelRouteScope>) -> CatalogView {
        let providers = self
            .effective_providers(scope)
            .into_iter()
            .filter_map(|(id, entry)| {
                if entry.unlisted {
                    return None;
                }
                let capabilities = entry
                    .routes
                    .iter()
                    .map(|(model, route)| (model.clone(), route.capabilities.clone()))
                    .collect();
                Some((id, (entry.provider.clone(), capabilities)))
            })
            .collect();
        (
            providers,
            self.default_model(&self.startup_default).cloned(),
        )
    }

    fn catalog_change(
        &mut self,
        previous: CatalogView,
        scope: Option<&ModelRouteScope>,
    ) -> Option<(PluginRunContext, CatalogChange)> {
        let context = self.events.clone()?;
        let current = self.catalog_view(scope);
        let revision = self.catalog_revision.checked_add(1)?;
        if scope.is_none()
            && let Some((provider_id, model_id)) = single_model_change(&previous, &current)
        {
            let capabilities = current
                .0
                .get(&provider_id)
                .and_then(|(_, models)| models.get(&model_id))
                .cloned();
            self.catalog_revision = revision;
            return Some((
                context,
                CatalogChange::Model(CatalogModelUpdated {
                    provider_id,
                    model_id,
                    revision,
                    capabilities,
                }),
            ));
        }
        let mut changed: BTreeSet<_> = previous
            .0
            .keys()
            .chain(current.0.keys())
            .filter(|id| previous.0.get(*id) != current.0.get(*id))
            .cloned()
            .collect();
        if previous.1 != current.1 {
            changed.extend(
                previous
                    .1
                    .into_iter()
                    .chain(current.1)
                    .filter_map(|model| model.provider_id),
            );
        } else if changed.is_empty() {
            return None;
        }
        self.catalog_revision = revision;
        Some((
            context,
            CatalogChange::Refresh(CatalogUpdated {
                revision,
                changed_provider_ids: changed.into_iter().collect(),
            }),
        ))
    }

    fn default_model<'a>(&'a self, startup: &'a ModelRef) -> Option<&'a ModelRef> {
        match &self.deployment_default {
            DeploymentDefault::Startup => Some(startup),
            DeploymentDefault::Published(model) => model.as_ref(),
        }
    }

    fn layers(&self, scope: &ModelRouteScope) -> impl DoubleEndedIterator<Item = &ScopedLayer> {
        let user = scope.workspace_id.as_ref().and_then(|_| {
            self.scoped
                .get(&ModelRouteScope::new(&scope.owner_id, None))
        });
        [self.scoped.get(scope), user].into_iter().flatten()
    }

    fn effective_provider(
        &self,
        scope: Option<&ModelRouteScope>,
        provider_id: &str,
    ) -> Option<&Arc<Registration>> {
        if let Some(scope) = scope {
            for layer in self.layers(scope) {
                if let Some(registration) = layer
                    .snapshots
                    .iter()
                    .find_map(|snapshot| snapshot.providers.get(provider_id))
                {
                    return Some(registration);
                }
                if layer
                    .snapshots
                    .iter()
                    .any(|snapshot| snapshot.masks.contains(provider_id))
                {
                    return None;
                }
            }
        }
        self.providers.get(provider_id)
    }

    fn effective_providers(
        &self,
        scope: Option<&ModelRouteScope>,
    ) -> BTreeMap<String, Arc<Registration>> {
        let mut providers = self.providers.clone();
        if let Some(scope) = scope {
            for layer in self.layers(scope).rev() {
                // 先移除下层被屏蔽的项，再合并同层所有来源，结果与登记顺序无关。
                for id in layer.snapshots.iter().flat_map(|snapshot| &snapshot.masks) {
                    providers.remove(id);
                }
                for snapshot in &layer.snapshots {
                    providers.extend(snapshot.providers.clone());
                }
            }
        }
        providers
    }
}

type CatalogView = (
    BTreeMap<String, (ModelProviderInfo, BTreeMap<String, ModelCapabilities>)>,
    Option<ModelRef>,
);

// Compare the committed public view. Credential rotation or an equivalent
// replacement is not a catalog edit. A provider-wide change stays a full refresh.
fn single_model_change(before: &CatalogView, after: &CatalogView) -> Option<(String, String)> {
    if before.1 != after.1 || !before.0.keys().eq(after.0.keys()) {
        return None;
    }
    let mut changed = None;
    for (provider, (old, previous)) in &before.0 {
        let (new, current) = &after.0[provider];
        if old.name != new.name || old.default_model != new.default_model {
            return None;
        }
        if old == new && previous == current {
            continue;
        }
        let mut edits = previous
            .keys()
            .filter(|id| previous.get(*id) != current.get(*id))
            .chain(current.keys().filter(|id| !previous.contains_key(*id)));
        // Pure reordering is a catalog refresh, not a single-model change.
        let id = edits.next()?;
        if changed.is_some() || edits.next().is_some() {
            return None;
        }
        changed = Some((provider.clone(), id.clone()));
    }
    changed
}

fn emit_catalog_change(
    change: Option<(PluginRunContext, CatalogChange)>,
    scope: Option<&ModelRouteScope>,
) {
    let Some((context, payload)) = change else {
        return;
    };
    // A full registry change during a forced deployment refresh is already
    // covered by the coordinator's completion notification. Capture the state
    // before spawning so a later completion cannot cause a duplicate signal.
    let refresh_pending = matches!(&payload, CatalogChange::Refresh(_))
        && scope.is_none()
        && context
            .context()
            .root()
            .get::<CatalogRefreshActivity>()
            .ok()
            .and_then(|activity| activity.call(|activity, _| (activity.0)()).ok())
            .unwrap_or(false);
    // Provider replacement can run under another plugin's configuration lock.
    let publisher = context.clone();
    let scope = scope.cloned();
    let _ = context.spawn_task(async move {
        match payload {
            CatalogChange::Refresh(refresh) => {
                let mut event = envelope::<CatalogUpdatedEvent, _>("cac-llm", refresh)
                    .with_visibility(CatalogUpdatedEvent::VISIBILITY);
                if refresh_pending {
                    event = event.with_visibility(core_domain_events::EventVisibility::Internal);
                }
                if let Some(scope) = scope {
                    event = event
                        .with_visibility(core_domain_events::EventVisibility::Internal)
                        .with_tags(BTreeMap::from([("owner_id".to_owned(), scope.owner_id)]));
                    if let Some(workspace) = scope.workspace_id {
                        event = event.with_workspace(workspace);
                    }
                }
                let _ = publisher.emit::<CatalogUpdatedEvent>(event);
            }
            CatalogChange::Model(model) => {
                let event = envelope::<CatalogModelUpdatedEvent, _>("cac-llm", model)
                    .with_visibility(CatalogModelUpdatedEvent::VISIBILITY);
                let _ = publisher.emit::<CatalogModelUpdatedEvent>(event);
            }
        }
    });
}

pub(crate) struct ModelRegistry {
    default: ModelRef,
    registry: Arc<ProviderRegistry>,
}

impl ModelRegistry {
    pub fn new(
        default: ModelRef,
        providers: Vec<ModelProviderInfo>,
        mut routes: BTreeMap<ModelRef, Arc<dyn ModelAdapter>>,
    ) -> Self {
        let providers = providers
            .into_iter()
            .map(|provider| {
                let adapters = provider
                    .models
                    .iter()
                    .filter_map(|model| {
                        let route = ModelRef {
                            provider_id: Some(provider.id.clone()),
                            model_id: model.clone(),
                        };
                        routes
                            .remove(&route)
                            .map(|adapter| (model.clone(), adapter))
                    })
                    .collect();
                (
                    provider.id.clone(),
                    Arc::new(Registration::new(provider, adapters)),
                )
            })
            .collect();
        Self {
            default: default.clone(),
            registry: Arc::new(RwLock::new(RegistryState {
                active: true,
                providers,
                scoped: BTreeMap::new(),
                deployment_default: DeploymentDefault::Startup,
                startup_default: default,
                catalog_revision: 0,
                events: None,
            })),
        }
    }

    pub(crate) fn with_events(self, context: PluginRunContext) -> Self {
        self.registry
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .events = Some(context);
        self
    }

    fn providers_in(&self, scope: Option<&ModelRouteScope>) -> Vec<ModelProviderInfo> {
        let entries: Vec<_> = match self.registry.read() {
            Ok(registry) => registry.effective_providers(scope).into_values().collect(),
            Err(_) => return Vec::new(),
        };
        entries
            .iter()
            .filter_map(|entry| entry.available_models())
            .collect()
    }

    fn resolve_unique_approval_identity_in(
        &self,
        scope: Option<&ModelRouteScope>,
        identity: &TextProviderIdentity,
    ) -> Option<ModelProviderService> {
        let registrations = self.registry.read().ok()?.effective_providers(scope);
        let mut matching = registrations
            .values()
            .flat_map(|entry| {
                entry
                    .routes
                    .iter()
                    .map(|(model, route)| (&entry.provider.id, model, route))
            })
            .filter(|(_, _, route)| {
                route.identity.approval.as_ref() == Some(identity) && route.is_active()
            });
        let (provider_id, model_id, route) = matching.next()?;
        if matching.next().is_some() {
            return None;
        }
        let model = ModelRef {
            provider_id: Some(provider_id.clone()),
            model_id: model_id.clone(),
        };
        self.bound_route(scope, &model, route.clone())
            .map(ModelProviderService::new)
    }

    /// Commit host admission while the selected route and identity are still published.
    /// The closure must not reenter the runtime.
    pub fn with_pinned_model<R>(
        &self,
        scope: Option<&ModelRouteScope>,
        model: &ModelRef,
        identity: &TextProviderIdentity,
        commit: impl FnOnce() -> R,
    ) -> Option<R> {
        let route = self.route(scope, model)?;
        if route.identity.approval.as_ref() != Some(identity) {
            return None;
        }
        let registry = self.registry.read().ok()?;
        registry.matches_route(scope, model, &route).then(commit)
    }

    /// Cordis 卸载后，持有旧服务引用的调用方也无法注册或准备新调用。
    pub fn retire(&self) {
        let retired = {
            let mut registry = self
                .registry
                .write()
                .unwrap_or_else(|error| error.into_inner());
            registry.active = false;
            for registration in registry.providers.values() {
                registration.lease.store(false, Ordering::Release);
            }
            for snapshot in registry.scoped.values().flat_map(|layer| &layer.snapshots) {
                snapshot.retire();
            }
            (
                std::mem::take(&mut registry.providers),
                std::mem::take(&mut registry.scoped),
            )
        };
        drop(retired);
    }

    fn replace_deployment_adapters(
        &self,
        handles: &mut Vec<AdapterHandle>,
        registrations: Vec<AdapterRegistration>,
        unlisted_provider_ids: &[String],
        default: Option<DeploymentDefault>,
    ) -> Result<(), ErrorCategory> {
        let mut registrations =
            validated_registrations(None, registrations, unlisted_provider_ids)?;
        if let Some(DeploymentDefault::Published(Some(model))) = &default
            // 省略接入标识的默认模型没有可校验的接入，按未注册处理。
            && !registrations
                .get(model.provider_id.as_deref().unwrap_or_default())
                .is_some_and(|registration| registration.routes.contains_key(&model.model_id))
        {
            return Err(ErrorCategory::Validation);
        }
        let runtime = Arc::downgrade(&self.registry);
        let owned: BTreeSet<_> = handles.iter().map(AdapterHandle::provider_id).collect();
        let mut registry = self
            .registry
            .write()
            .map_err(|_| ErrorCategory::Unavailable)?;
        if !registry.active {
            return Err(ErrorCategory::Unavailable);
        }
        if handles.iter().any(|handle| {
            let Some(handle) = handle.backend_as::<DeploymentLease>() else {
                return true;
            };
            !Weak::ptr_eq(&runtime, &handle.registry)
                || !registry
                    .providers
                    .get(&handle.provider_id)
                    .is_some_and(|registration| Arc::ptr_eq(&registration.lease, &handle.lease))
        }) || registrations
            .keys()
            .any(|id| registry.providers.contains_key(id) && !owned.contains(id.as_str()))
        {
            return Err(ErrorCategory::Conflict);
        }

        let before = registry.catalog_view(None);
        let mut replacements = Vec::with_capacity(registrations.len());
        let mut retired = Vec::new();
        let mut retired_handles = Vec::new();
        for handle in std::mem::take(handles) {
            let lease = handle
                .backend_as::<DeploymentLease>()
                .expect("validated registration handle");
            if let Some(proposed) = registrations.get(&lease.provider_id)
                && registry.providers[&lease.provider_id].equivalent_to(proposed)
            {
                retired.extend(registrations.remove(&lease.provider_id));
                replacements.push(handle);
            } else {
                lease.lease.store(false, Ordering::Release);
                retired.extend(registry.providers.remove(&lease.provider_id));
                retired_handles.push(handle);
            }
        }
        replacements.extend(self.handles_for(&registrations));
        registry.providers.extend(registrations);
        if let Some(default) = default {
            registry.deployment_default = default;
        }
        *handles = replacements;
        let change = registry.catalog_change(before, None);
        drop(registry);
        emit_catalog_change(change, None);
        drop(retired);
        drop(retired_handles);
        Ok(())
    }

    fn handles_for(
        &self,
        registrations: &BTreeMap<String, Arc<Registration>>,
    ) -> Vec<AdapterHandle> {
        registrations
            .iter()
            .map(|(provider_id, registration)| {
                AdapterHandle::new(DeploymentLease {
                    registry: Arc::downgrade(&self.registry),
                    provider_id: provider_id.clone(),
                    lease: registration.lease.clone(),
                })
            })
            .collect()
    }

    fn route(&self, scope: Option<&ModelRouteScope>, model: &ModelRef) -> Option<AdapterRoute> {
        // 省略接入标识的引用尚未绑定到具体接入，没有可解析的路由。
        let provider_id = model.provider_id.as_deref()?;
        let route = self
            .registry
            .read()
            .ok()?
            .effective_provider(scope, provider_id)?
            .routes
            .get(&model.model_id)?
            .clone();
        self.bound_route(scope, model, route)
    }

    /// 给工作区路由记下作用域和 Provider，用于分发前复核这条绑定是否仍然有效。
    fn bound_route(
        &self,
        scope: Option<&ModelRouteScope>,
        model: &ModelRef,
        mut route: AdapterRoute,
    ) -> Option<AdapterRoute> {
        // 作用域绑定只在接入标识已知时记录；省略时留空，由调用方在解析后重新绑定。
        if let (Some(scope), Some(provider_id)) = (scope, model.provider_id.as_deref()) {
            route.scope_pin = Some(ScopePin {
                registry: Arc::downgrade(&self.registry),
                scope: scope.clone(),
                provider_id: provider_id.to_owned(),
            });
        }
        route.is_active().then_some(route)
    }
}

impl ModelSelectionCatalog for ModelRegistry {
    fn deployment_default(&self) -> &ModelRef {
        self.default_model()
    }

    fn deployment_default_snapshot(&self) -> Option<ModelRef> {
        self.effective_default()
    }

    fn is_available(&self, model: &ModelRef) -> bool {
        self.route(None, model).is_some()
    }

    fn deployment_default_for(&self, scope: &ModelRouteScope) -> Option<ModelRef> {
        self.default_for(scope)
    }

    fn is_available_for(&self, scope: &ModelRouteScope, model: &ModelRef) -> bool {
        self.route(Some(scope), model).is_some()
    }

    fn role_model(
        &self,
        scope: Option<&ModelRouteScope>,
        preferred_provider: Option<&str>,
        role: ModelRole,
    ) -> Option<ModelRef> {
        if role == ModelRole::Classifier {
            return None;
        }
        let registrations = self.registry.read().ok()?.effective_providers(scope);
        let candidates: Vec<_> = registrations
            .iter()
            .filter(|(_, registration)| !registration.unlisted)
            .flat_map(|(provider, registration)| {
                registration
                    .provider
                    .models
                    .iter()
                    .filter_map(move |model| {
                        registration
                            .routes
                            .get(model)
                            .filter(|route| route.is_active())
                            .map(|route| (provider, model, route))
                    })
            })
            .collect();
        let find_preferred_role = |role| {
            candidates.iter().find(|(provider, _, route)| {
                Some(provider.as_str()) == preferred_provider && route.roles.contains(&role)
            })
        };
        // 指定接入的 Small 由选模层兜底；无偏好时仍按目录解析角色。
        let resolved = if role == ModelRole::Small && preferred_provider.is_some() {
            find_preferred_role(role)
        } else {
            let find_role = |role| {
                find_preferred_role(role).or_else(|| {
                    candidates
                        .iter()
                        .find(|(_, _, route)| route.roles.contains(&role))
                })
            };
            find_role(role)
                .or_else(|| {
                    if matches!(role, ModelRole::Deep | ModelRole::Vl) {
                        find_role(ModelRole::Main)
                    } else {
                        None
                    }
                })
                .or_else(|| candidates.first())
        }?;
        Some(ModelRef {
            provider_id: Some(resolved.0.clone()),
            model_id: resolved.1.clone(),
        })
    }

    fn commit_if_available(
        &self,
        model: &ModelRef,
        commit: ModelSelectionCommit<'_>,
    ) -> Result<(), ModelSelectionError> {
        self.commit_model_selection(None, model, commit)
    }

    fn commit_if_available_for(
        &self,
        scope: &ModelRouteScope,
        model: &ModelRef,
        commit: ModelSelectionCommit<'_>,
    ) -> Result<(), ModelSelectionError> {
        self.commit_model_selection(Some(scope), model, commit)
    }
}

impl ModelRegistry {
    fn commit_model_selection(
        &self,
        scope: Option<&ModelRouteScope>,
        model: &ModelRef,
        commit: ModelSelectionCommit<'_>,
    ) -> Result<(), ModelSelectionError> {
        // Evaluate adapter readiness outside the registry lock. Once the write is
        // admitted, registry mutations wait until it is durably committed.
        let route = self
            .route(scope, model)
            .ok_or(ModelSelectionError::ModelUnavailable)?;
        let registry = self
            .registry
            .read()
            .map_err(|_| ModelSelectionError::Unavailable)?;
        if !registry.matches_route(scope, model, &route) {
            return Err(ModelSelectionError::ModelUnavailable);
        }
        commit()
    }
}

impl RegistryState {
    fn matches_route(
        &self,
        scope: Option<&ModelRouteScope>,
        model: &ModelRef,
        route: &AdapterRoute,
    ) -> bool {
        route.accepts_new_calls()
            && model
                .provider_id
                .as_deref()
                .and_then(|provider_id| self.effective_provider(scope, provider_id))
                .is_some_and(|entry| Arc::ptr_eq(&entry.lease, &route.lease))
    }
}

impl Drop for ModelRegistry {
    fn drop(&mut self) {
        self.retire();
    }
}

/// Owns a scoped publication under one plugin lifetime.
struct ScopedLease {
    registry: Weak<ProviderRegistry>,
    scope: ModelRouteScope,
    owner: Arc<()>,
}

impl ScopedAdapterLease for ScopedLease {
    /// Refresh one published provider without retiring its prepared calls.
    /// Configuration replacement and discovery are separate publication paths.
    fn update_catalog(
        &self,
        provider: ModelProviderInfo,
        adapters: BTreeMap<String, Arc<dyn ModelAdapter>>,
    ) -> Result<(), ErrorCategory> {
        let provider_id = provider.id.clone();
        let mut registration = Registration::validated(provider, adapters)?;
        registration.bind_scope(&self.scope);
        // Adapters may own other registration handles. Drop displaced adapters
        // only after releasing the registry lock, including on validation failure.
        let mut displaced = Vec::new();
        let registry = self.registry.upgrade().ok_or(ErrorCategory::Unavailable)?;
        let mut registry = registry.write().map_err(|_| ErrorCategory::Unavailable)?;
        let before = registry.catalog_view(Some(&self.scope));
        let layer = registry
            .scoped
            .get_mut(&self.scope)
            .ok_or(ErrorCategory::Unavailable)?;
        let snapshot = layer
            .snapshots
            .iter_mut()
            .find(|snapshot| snapshot.providers.contains_key(&provider_id))
            .ok_or(ErrorCategory::Unavailable)?;
        if !Arc::ptr_eq(&snapshot.owner, &self.owner) {
            return Err(ErrorCategory::Conflict);
        }
        let previous = snapshot
            .providers
            .get_mut(&provider_id)
            .ok_or(ErrorCategory::Unavailable)?;
        if !previous.lease.load(Ordering::Acquire) {
            return Err(ErrorCategory::Unavailable);
        }
        if previous.provider.default_model != registration.provider.default_model {
            return Err(ErrorCategory::Conflict);
        }
        registration.refresh_from(previous, &mut displaced)?;
        let retired = std::mem::replace(previous, Arc::new(registration));
        let change = registry.catalog_change(before, Some(&self.scope));
        drop(registry);
        emit_catalog_change(change, Some(&self.scope));
        drop(retired);
        Ok(())
    }

    /// Validate the entire replacement before any existing route can be retired.
    fn replace(
        &self,
        registrations: Vec<AdapterRegistration>,
        shadowed_provider_ids: Vec<String>,
    ) -> Result<(), ErrorCategory> {
        self.replace_with_visibility(registrations, shadowed_provider_ids, &[])
    }

    fn replace_with_visibility(
        &self,
        registrations: Vec<AdapterRegistration>,
        shadowed_provider_ids: Vec<String>,
        unlisted_provider_ids: &[String],
    ) -> Result<(), ErrorCategory> {
        let mut pending = ScopedRegistrations::new(
            &self.scope,
            registrations,
            shadowed_provider_ids,
            unlisted_provider_ids,
        )?;
        pending.owner = self.owner.clone();
        let registry = self.registry.upgrade().ok_or(ErrorCategory::Unavailable)?;
        let mut registry = registry.write().map_err(|_| ErrorCategory::Unavailable)?;
        let before = registry.catalog_view(Some(&self.scope));
        let layer = registry
            .scoped
            .get_mut(&self.scope)
            .ok_or(ErrorCategory::Unavailable)?;
        let index = layer
            .owner_index(&self.owner)
            .ok_or(ErrorCategory::Conflict)?;
        layer.check_conflicts(&pending)?;
        let previous = &mut layer.snapshots[index];
        let mut superseded = Vec::new();
        for (provider_id, proposed) in &mut pending.providers {
            if previous
                .providers
                .get(provider_id)
                .is_some_and(|current| current.equivalent_to(proposed))
                && let Some(current) = previous.providers.remove(provider_id)
            {
                superseded.push(std::mem::replace(proposed, current));
            }
        }
        previous.retire();
        let retired = std::mem::replace(previous, pending);
        let change = registry.catalog_change(before, Some(&self.scope));
        drop(registry);
        emit_catalog_change(change, Some(&self.scope));
        drop(retired);
        drop(superseded);
        Ok(())
    }
}

impl Drop for ScopedLease {
    fn drop(&mut self) {
        let result = self.registry.upgrade().and_then(|registry| {
            let mut registry = registry.write().unwrap_or_else(|error| error.into_inner());
            let before = registry.catalog_view(Some(&self.scope));
            let layer = registry.scoped.get_mut(&self.scope)?;
            let index = layer.owner_index(&self.owner)?;
            let removed = layer.snapshots.remove(index);
            removed.retire();
            if layer.snapshots.is_empty() {
                registry.scoped.remove(&self.scope);
            }
            let change = registry.catalog_change(before, Some(&self.scope));
            Some((removed, change))
        });
        if let Some((removed, change)) = result {
            emit_catalog_change(change, Some(&self.scope));
            drop(removed);
        }
    }
}

impl ScopedRegistrations {
    fn new(
        scope: &ModelRouteScope,
        registrations: Vec<AdapterRegistration>,
        shadowed_provider_ids: Vec<String>,
        unlisted_provider_ids: &[String],
    ) -> Result<Self, ErrorCategory> {
        let providers = validated_registrations(Some(scope), registrations, unlisted_provider_ids)?;
        let masks: BTreeSet<_> = shadowed_provider_ids.into_iter().collect();
        if masks.iter().any(|id| id.trim().is_empty()) {
            return Err(ErrorCategory::Validation);
        }
        Ok(Self {
            providers,
            masks,
            owner: Arc::new(()),
        })
    }

    fn retire(&self) {
        for registration in self.providers.values() {
            registration.lease.store(false, Ordering::Release);
        }
    }
}

fn validated_registrations(
    scope: Option<&ModelRouteScope>,
    registrations: Vec<AdapterRegistration>,
    unlisted_provider_ids: &[String],
) -> Result<BTreeMap<String, Arc<Registration>>, ErrorCategory> {
    let mut providers = BTreeMap::new();
    for (provider, adapters) in registrations {
        let mut registration = Registration::validated(provider, adapters)?;
        let provider_id = registration.provider.id.clone();
        registration.unlisted = unlisted_provider_ids.contains(&provider_id);
        if let Some(scope) = scope {
            registration.bind_scope(scope);
        }
        if providers
            .insert(provider_id, Arc::new(registration))
            .is_some()
        {
            return Err(ErrorCategory::Conflict);
        }
    }
    if unlisted_provider_ids
        .iter()
        .any(|id| !providers.contains_key(id))
    {
        return Err(ErrorCategory::Validation);
    }
    Ok(providers)
}

/// 单一接入代次的拥有者。配置变更可原子替换该代次。
struct DeploymentLease {
    registry: Weak<ProviderRegistry>,
    provider_id: String,
    lease: Arc<AtomicBool>,
}

impl AdapterLease for DeploymentLease {
    fn provider_id(&self) -> &str {
        &self.provider_id
    }

    /// Refresh model discovery without retiring calls already prepared for this provider.
    fn update_catalog(
        &self,
        provider: ModelProviderInfo,
        adapters: BTreeMap<String, Arc<dyn ModelAdapter>>,
    ) -> Result<(), ErrorCategory> {
        if provider.id != self.provider_id {
            return Err(ErrorCategory::Validation);
        }
        let mut registration = Registration::validated(provider, adapters)?;
        // The last reference to a proposed adapter can own another registration handle.
        let mut displaced = Vec::new();
        let registry = self.registry.upgrade().ok_or(ErrorCategory::Unavailable)?;
        let mut registry = registry.write().map_err(|_| ErrorCategory::Unavailable)?;
        let before = registry.catalog_view(None);
        let previous = registry
            .providers
            .get_mut(&self.provider_id)
            .ok_or(ErrorCategory::Unavailable)?;
        if !Arc::ptr_eq(&previous.lease, &self.lease) || !self.lease.load(Ordering::Acquire) {
            return Err(ErrorCategory::Conflict);
        }
        registration.refresh_from(previous, &mut displaced)?;
        let retired = std::mem::replace(previous, Arc::new(registration));
        let change = registry.catalog_change(before, None);
        drop(registry);
        emit_catalog_change(change, None);
        drop(retired);
        Ok(())
    }

    fn replace(
        &mut self,
        provider: ModelProviderInfo,
        adapters: BTreeMap<String, Arc<dyn ModelAdapter>>,
    ) -> Result<(), ErrorCategory> {
        if provider.id != self.provider_id {
            return Err(ErrorCategory::Validation);
        }
        let mut registration = Registration::validated(provider, adapters)?;
        let registry = self.registry.upgrade().ok_or(ErrorCategory::Unavailable)?;
        let mut registry = registry.write().map_err(|_| ErrorCategory::Unavailable)?;
        let before = registry.catalog_view(None);
        let previous = registry
            .providers
            .get_mut(&self.provider_id)
            .ok_or(ErrorCategory::Unavailable)?;
        if !Arc::ptr_eq(&previous.lease, &self.lease) || !self.lease.load(Ordering::Acquire) {
            return Err(ErrorCategory::Conflict);
        }
        registration.unlisted = previous.unlisted;
        let registration = Arc::new(registration);
        self.lease.store(false, Ordering::Release);
        self.lease = registration.lease.clone();
        let retired = std::mem::replace(previous, registration);
        let change = registry.catalog_change(before, None);
        drop(registry);
        emit_catalog_change(change, None);
        drop(retired);
        Ok(())
    }
}

impl Drop for DeploymentLease {
    fn drop(&mut self) {
        let result = self.registry.upgrade().and_then(|registry| {
            let mut registry = registry.write().unwrap_or_else(|error| error.into_inner());
            let before = registry.catalog_view(None);
            self.lease.store(false, Ordering::Release);
            if Arc::ptr_eq(
                &registry.providers.get(&self.provider_id)?.lease,
                &self.lease,
            ) {
                let removed = registry.providers.remove(&self.provider_id);
                Some((removed, registry.catalog_change(before, None)))
            } else {
                None
            }
        });
        if let Some((removed, change)) = result {
            emit_catalog_change(change, None);
            drop(removed);
        }
    }
}

struct Registration {
    provider: ModelProviderInfo,
    routes: BTreeMap<String, AdapterRoute>,
    lease: Arc<AtomicBool>,
    unlisted: bool,
}

impl Registration {
    fn bind_scope(&mut self, scope: &ModelRouteScope) {
        for route in self.routes.values_mut() {
            agent_model_inference_support::scope_adapter_identity(
                &mut route.identity,
                scope,
                &self.provider.id,
            );
        }
    }

    fn refresh_from(
        &mut self,
        previous: &Self,
        displaced: &mut Vec<AdapterRoute>,
    ) -> Result<(), ErrorCategory> {
        for (model, route) in &mut self.routes {
            if let Some(existing) = previous.routes.get(model) {
                if existing.identity != route.identity
                    || existing.revision != route.revision
                    || existing.roles != route.roles
                    || existing.capabilities != route.capabilities
                    || existing.retry_max_attempts != route.retry_max_attempts
                    || existing.protocol_profile != route.protocol_profile
                {
                    return Err(ErrorCategory::Conflict);
                }
                displaced.push(std::mem::replace(route, existing.clone()));
            } else {
                route.lease = previous.lease.clone();
            }
        }
        for (model, route) in &previous.routes {
            if !self.routes.contains_key(model) {
                route.listed.store(false, Ordering::Release);
            }
        }
        self.lease = previous.lease.clone();
        self.unlisted = previous.unlisted;
        Ok(())
    }

    fn equivalent_to(&self, proposed: &Self) -> bool {
        self.provider == proposed.provider
            && self.unlisted == proposed.unlisted
            && self.routes.len() == proposed.routes.len()
            && self.routes.iter().all(|(model, current)| {
                proposed.routes.get(model).is_some_and(|candidate| {
                    candidate.identity == current.identity
                        && candidate.roles == current.roles
                        && candidate.capabilities == current.capabilities
                        && candidate.retry_max_attempts == current.retry_max_attempts
                        && candidate.protocol_profile == current.protocol_profile
                        && (Arc::ptr_eq(&current.adapter, &candidate.adapter)
                            || (current.revision.is_some()
                                && current.identity.pins_dispatch_configuration
                                && candidate.revision == current.revision))
                })
            })
    }

    fn validated(
        mut provider: ModelProviderInfo,
        adapters: BTreeMap<String, Arc<dyn ModelAdapter>>,
    ) -> Result<Self, ErrorCategory> {
        if provider.id.trim().is_empty()
            || provider.name.trim().is_empty()
            || !adapters.contains_key(&provider.default_model)
            || adapters.keys().any(|model| model.trim().is_empty())
        {
            return Err(ErrorCategory::Validation);
        }
        let mut listed = BTreeSet::new();
        provider
            .models
            .retain(|model| adapters.contains_key(model) && listed.insert(model.clone()));
        provider.models.extend(
            adapters
                .keys()
                .filter(|model| !listed.contains(*model))
                .cloned(),
        );
        let registration = Self::new(provider, adapters);
        if registration
            .routes
            .values()
            .any(|route| route.identity.approval.is_none())
        {
            return Err(ErrorCategory::Validation);
        }
        Ok(registration)
    }

    fn new(provider: ModelProviderInfo, adapters: BTreeMap<String, Arc<dyn ModelAdapter>>) -> Self {
        let lease = Arc::new(AtomicBool::new(true));
        let routes = adapters
            .into_iter()
            .map(|(model, adapter)| {
                let model_ref = ModelRef {
                    provider_id: Some(provider.id.clone()),
                    model_id: model.clone(),
                };
                (model, AdapterRoute::new(model_ref, adapter, lease.clone()))
            })
            .collect();
        Self {
            provider,
            routes,
            lease,
            unlisted: false,
        }
    }

    fn available_models(&self) -> Option<ModelProviderInfo> {
        if self.unlisted {
            return None;
        }
        let mut provider = self.provider.clone();
        provider.models.retain(|model| {
            self.routes
                .get(model)
                .is_some_and(|route| route.adapter.is_active())
        });
        if !provider.models.contains(&provider.default_model) {
            provider.default_model = provider.models.first()?.clone();
        }
        Some(provider)
    }
}

#[derive(Clone)]
struct AdapterRoute {
    adapter: Arc<dyn ModelAdapter>,
    identity: ModelAdapterIdentity,
    revision: Option<[u8; 32]>,
    roles: Vec<ModelRole>,
    capabilities: ModelCapabilities,
    retry_max_attempts: NonZeroU32,
    protocol_profile: Option<String>,
    model_ref: ModelRef,
    lease: Arc<AtomicBool>,
    listed: Arc<AtomicBool>,
    scope_pin: Option<ScopePin>,
}

/// Wrap the exact adapter selected by a host Turn in the same model route as
/// catalog-backed calls. Its readiness remains owned by the adapter.
pub fn provider_for_turn(model: ModelRef, adapter: Arc<dyn ModelAdapter>) -> ModelProviderService {
    ModelProviderService::new(AdapterRoute::new(
        model,
        adapter,
        Arc::new(AtomicBool::new(true)),
    ))
}

#[derive(Clone)]
struct ScopePin {
    registry: Weak<ProviderRegistry>,
    scope: ModelRouteScope,
    provider_id: String,
}

impl ScopePin {
    fn is_current(&self, lease: &Arc<AtomicBool>) -> bool {
        self.registry.upgrade().is_some_and(|registry| {
            registry.read().is_ok_and(|registry| {
                registry
                    .effective_provider(Some(&self.scope), &self.provider_id)
                    .is_some_and(|registration| Arc::ptr_eq(&registration.lease, lease))
            })
        })
    }
}

impl AdapterRoute {
    fn new(model_ref: ModelRef, adapter: Arc<dyn ModelAdapter>, lease: Arc<AtomicBool>) -> Self {
        Self {
            identity: adapter.identity(),
            revision: adapter.publication_revision(),
            roles: adapter.model_roles().to_vec(),
            capabilities: adapter.model_capabilities(),
            retry_max_attempts: adapter.retry_max_attempts(),
            protocol_profile: adapter.protocol_profile().map(str::to_owned),
            adapter,
            model_ref,
            lease,
            listed: Arc::new(AtomicBool::new(true)),
            scope_pin: None,
        }
    }

    fn accepts_new_calls(&self) -> bool {
        self.lease.load(Ordering::Acquire) && self.listed.load(Ordering::Acquire)
    }

    fn require_active(&self) -> Result<(), ErrorCategory> {
        if self.is_active() {
            Ok(())
        } else {
            Err(ErrorCategory::Unavailable)
        }
    }

    fn bind_model(&self) -> Result<PinnedRoute, ErrorCategory> {
        self.require_active()?;
        Ok(PinnedRoute {
            route: self.clone(),
            dispatched: false,
        })
    }

    fn check_start(&self, context: &CallContext) -> Result<(), ErrorCategory> {
        // A prepared call retains its adapter across model discovery updates.
        if !self.adapter.is_active()
            || !self.lease.load(Ordering::Acquire)
            || !self.scope_is_current()
        {
            return Err(ErrorCategory::Unavailable);
        }
        if context.is_cancelled() {
            return Err(ErrorCategory::Cancelled);
        }
        if Instant::now() >= context.deadline {
            return Err(ErrorCategory::Timeout);
        }
        Ok(())
    }

    fn scope_is_current(&self) -> bool {
        self.scope_pin
            .as_ref()
            .is_none_or(|pin| pin.is_current(&self.lease))
    }
}

/// 冻结适配器和代次的底层路由，由模型域推理入口在派发时消费。
struct PinnedRoute {
    route: AdapterRoute,
    dispatched: bool,
}

impl PinnedRoute {
    fn bind_retry_check(&self, context: &mut CallContext) {
        let bound = self.route.clone();
        let agent =
            crate::reasoning_policy::AgentPreference::matching(context, &bound.model_ref.model_id);
        // 自定义接入在重试前检查路由。兼容回退也会消耗一次相同的 HTTP 尝试预算。
        context.set_model_route_check(move || {
            bound.is_active() && agent.as_ref().is_none_or(|a| a.can_retry())
        });
    }
}

impl BoundRouteBackend for PinnedRoute {
    fn model_ref(&self) -> &ModelRef {
        &self.route.model_ref
    }

    fn model_capabilities(&self) -> &ModelCapabilities {
        &self.route.capabilities
    }

    fn retry_max_attempts(&self) -> NonZeroU32 {
        self.route.retry_max_attempts
    }

    fn publication_revision(&self) -> Option<[u8; 32]> {
        self.route.revision
    }

    fn protocol_profile(&self) -> Option<&str> {
        self.route.protocol_profile.as_deref()
    }

    fn supports_stop_sequences(&self) -> bool {
        self.route.adapter.supports_stop_sequences()
    }

    fn dispatch_structured(
        &mut self,
        call: model_access_contracts::inference::AdapterCall,
        mut context: CallContext,
        remaining_tokens: u64,
    ) -> Result<model_access_contracts::inference::ChunkStream, ErrorCategory> {
        if std::mem::replace(&mut self.dispatched, true) {
            return Err(ErrorCategory::Conflict);
        }
        self.route.check_start(&context)?;
        let can_fall_back = call.tools.is_empty();
        self.bind_retry_check(&mut context);
        let result = self
            .route
            .adapter
            .stream_structured(call, context, remaining_tokens);
        // Legacy adapters decline structured dispatch before opening a stream.
        // Keep the same prepared route available for a tool-free compatibility call.
        self.dispatched = !(can_fall_back && matches!(&result, Err(ErrorCategory::Validation)));
        result
    }

    /// 绑定一次内核流分发。创建时复核路由，首次轮询时再次检查代次、取消和截止时间。
    fn dispatch_chunks<'a>(
        &'a mut self,
        request: KernelModelRequest<'a>,
        mut context: CallContext,
    ) -> Result<ModelChunkStream<'a>, ErrorCategory> {
        if std::mem::replace(&mut self.dispatched, true) {
            return Err(ErrorCategory::Conflict);
        }
        self.route.check_start(&context)?;
        self.bind_retry_check(&mut context);
        let route = &self.route;
        let start = stream::once(async move {
            // 流是惰性的。直到首次轮询才允许打开出站调用。
            if let Err(error) = route.check_start(&context) {
                return Box::pin(stream::iter([ModelChunk::Finish(Err(error.into()))]))
                    as ModelChunkStream<'a>;
            }
            route.adapter.stream(request, context)
        });
        Ok(Box::pin(start.flatten()))
    }
}

impl PinnedRoute {
    /// 供内核端口聚合已绑定路由的兼容事件。
    async fn collect_reply(
        &mut self,
        request: KernelModelRequest<'_>,
        context: CallContext,
    ) -> Result<ModelReply, ModelFailure> {
        let mut context = context;
        context.enforce_model_single_shot();
        let model = self.route.model_ref.clone();
        let mut stream = self.dispatch_chunks(request, context.clone())?;
        let mut log = CallLog::start(
            &model,
            &context,
            CallPurpose::Auxiliary,
            uuid::Uuid::new_v4(),
        );
        let result = loop {
            match log
                .wire
                .scope(async {
                    stream.next().await.unwrap_or_else(|| {
                        ModelChunk::Finish(Err(Truncation::InternalStream.failure()))
                    })
                })
                .await
            {
                ModelChunk::TextDelta { text, .. } => {
                    if !text.is_empty() {
                        log.first_token();
                    }
                    context.emit_token(&text);
                }
                ModelChunk::Start(header) => log.response_model(header.model_id.as_deref()),
                ModelChunk::BlockCompleted { .. } => {}
                ModelChunk::Finish(result) => break result,
            }
        };
        match &result {
            Ok(reply) => log.success(&reply.usage, None),
            Err(error) => log.model_failure(error),
        }
        result
    }
}

impl ModelBackend for AdapterRoute {
    fn is_active(&self) -> bool {
        self.adapter.is_active() && self.accepts_new_calls() && self.scope_is_current()
    }

    fn bind_model(&self) -> Result<BoundModelRoute, ErrorCategory> {
        AdapterRoute::bind_model(self).map(BoundModelRoute::new)
    }

    fn preflight(
        &self,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        self.require_active()?;
        self.adapter.preflight(request, context)
    }

    fn text_provider_identity(&self) -> Option<TextProviderIdentity> {
        self.identity.text.clone()
    }

    fn approval_provider_identity(&self) -> Option<TextProviderIdentity> {
        self.identity.approval.clone()
    }

    fn pins_dispatch_configuration(&self) -> bool {
        self.identity.pins_dispatch_configuration
    }

    fn stream<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        Box::pin(stream::once(async move {
            ModelChunk::Finish(ModelBackend::complete(self, request, context).await)
        }))
    }

    fn complete<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelFuture<'a> {
        Box::pin(async move { self.bind_model()?.collect_reply(request, context).await })
    }
}

impl ModelRuntimeBackend for ModelRegistry {
    fn default_model(&self) -> &ModelRef {
        &self.default
    }

    fn effective_default(&self) -> Option<ModelRef> {
        let model = self
            .registry
            .read()
            .ok()?
            .default_model(&self.default)?
            .clone();
        self.route(None, &model).map(|_| model)
    }

    fn providers(&self) -> Vec<ModelProviderInfo> {
        self.providers_in(None)
    }

    fn providers_for(&self, scope: &ModelRouteScope) -> Vec<ModelProviderInfo> {
        self.providers_in(Some(scope))
    }

    fn resolve(&self, model: &ModelRef) -> Option<ModelProviderService> {
        self.route(None, model).map(ModelProviderService::new)
    }

    fn resolve_for(
        &self,
        scope: &ModelRouteScope,
        model: &ModelRef,
    ) -> Option<ModelProviderService> {
        self.route(Some(scope), model)
            .map(ModelProviderService::new)
    }

    fn default_for(&self, scope: &ModelRouteScope) -> Option<ModelRef> {
        let registry = self.registry.read().ok()?;
        let configured_default = registry.default_model(&self.default).cloned();
        let scoped_ids: BTreeSet<_> = registry
            .layers(scope)
            .flat_map(|layer| &layer.snapshots)
            .flat_map(|snapshot| snapshot.providers.keys().cloned())
            .collect();
        let providers = registry.effective_providers(Some(scope));
        drop(registry);
        if let Some(default) = &configured_default
            && default
                .provider_id
                .as_deref()
                .and_then(|provider_id| providers.get(provider_id))
                .and_then(|provider| provider.routes.get(&default.model_id))
                .is_some_and(AdapterRoute::is_active)
        {
            return configured_default;
        }
        let providers: Vec<_> = providers
            .values()
            .filter_map(|entry| entry.available_models())
            .collect();
        // A trusted scoped configuration can provide its own default. Unrelated
        // deployment providers must not silently substitute an unavailable default.
        let mut scoped = providers
            .iter()
            .filter(|provider| scoped_ids.contains(&provider.id));
        let provider = scoped
            .clone()
            .find(|provider| {
                configured_default
                    .as_ref()
                    .is_some_and(|model| Some(provider.id.as_str()) == model.provider_id.as_deref())
            })
            .or_else(|| scoped.next())?;
        Some(ModelRef {
            provider_id: Some(provider.id.clone()),
            model_id: provider.default_model.clone(),
        })
    }

    /// Resolve a historical binding that predates explicit model references.
    /// An identity shared by multiple active models is ambiguous.
    fn resolve_unique_approval_identity(
        &self,
        identity: &TextProviderIdentity,
    ) -> Option<ModelProviderService> {
        self.resolve_unique_approval_identity_in(None, identity)
    }

    fn resolve_unique_approval_identity_for(
        &self,
        scope: &ModelRouteScope,
        identity: &TextProviderIdentity,
    ) -> Option<ModelProviderService> {
        self.resolve_unique_approval_identity_in(Some(scope), identity)
    }

    fn bind_model(&self, model: &ModelRef) -> Result<BoundModelRoute, ErrorCategory> {
        self.route(None, model)
            .ok_or(ErrorCategory::Unavailable)?
            .bind_model()
            .map(BoundModelRoute::new)
    }

    fn bind_model_for(
        &self,
        scope: &ModelRouteScope,
        model: &ModelRef,
    ) -> Result<BoundModelRoute, ErrorCategory> {
        self.route(Some(scope), model)
            .ok_or(ErrorCategory::Unavailable)?
            .bind_model()
            .map(BoundModelRoute::new)
    }

    fn model_capabilities_for(
        &self,
        scope: Option<&ModelRouteScope>,
        model: &ModelRef,
    ) -> Option<ModelCapabilities> {
        self.route(scope, model).map(|route| route.capabilities)
    }

    /// 注册开放路由，句柄退役时新调用不再取得该代次。
    fn register_adapter(
        &self,
        provider: ModelProviderInfo,
        adapters: BTreeMap<String, Arc<dyn ModelAdapter>>,
    ) -> Result<AdapterHandle, ErrorCategory> {
        self.register_adapters(vec![(provider, adapters)], &[])?
            .pop()
            .ok_or(ErrorCategory::Unavailable)
    }

    /// Publish a complete batch together. Compatibility routes may remain callable
    /// by exact ID without being offered in the normal catalog.
    fn register_adapters(
        &self,
        registrations: Vec<AdapterRegistration>,
        unlisted_provider_ids: &[String],
    ) -> Result<Vec<AdapterHandle>, ErrorCategory> {
        let registrations = validated_registrations(None, registrations, unlisted_provider_ids)?;
        let mut registry = self
            .registry
            .write()
            .map_err(|_| ErrorCategory::Unavailable)?;
        if !registry.active {
            return Err(ErrorCategory::Unavailable);
        }
        if registrations
            .keys()
            .any(|id| registry.providers.contains_key(id))
        {
            return Err(ErrorCategory::Conflict);
        }
        let before = registry.catalog_view(None);
        let handles = self.handles_for(&registrations);
        registry.providers.extend(registrations);
        let change = registry.catalog_change(before, None);
        drop(registry);
        emit_catalog_change(change, None);
        Ok(handles)
    }

    /// Replace only the deployment registrations owned by the supplied handles.
    /// Validation and conflict checks leave the current publication unchanged on failure.
    fn replace_registered_adapters(
        &self,
        handles: &mut Vec<AdapterHandle>,
        registrations: Vec<AdapterRegistration>,
        unlisted_provider_ids: &[String],
    ) -> Result<(), ErrorCategory> {
        self.replace_deployment_adapters(handles, registrations, unlisted_provider_ids, None)
    }

    fn replace_registered_adapters_with_default(
        &self,
        handles: &mut Vec<AdapterHandle>,
        registrations: Vec<AdapterRegistration>,
        unlisted_provider_ids: &[String],
        default: Option<ModelRef>,
    ) -> Result<(), ErrorCategory> {
        self.replace_deployment_adapters(
            handles,
            registrations,
            unlisted_provider_ids,
            Some(DeploymentDefault::Published(default)),
        )
    }

    /// 发布完整的作用域视图。无可用适配器的项目接入仍可遮蔽同名低优先级接入。
    fn register_scoped_adapters(
        &self,
        scope: &ModelRouteScope,
        registrations: Vec<AdapterRegistration>,
        shadowed_provider_ids: Vec<String>,
    ) -> Result<ScopedAdapterHandle, ErrorCategory> {
        self.register_scoped_adapters_with_visibility(
            scope,
            registrations,
            shadowed_provider_ids,
            &[],
        )
    }

    fn register_scoped_adapters_with_visibility(
        &self,
        scope: &ModelRouteScope,
        registrations: Vec<AdapterRegistration>,
        shadowed_provider_ids: Vec<String>,
        unlisted_provider_ids: &[String],
    ) -> Result<ScopedAdapterHandle, ErrorCategory> {
        if scope.owner_id.trim().is_empty()
            || scope
                .workspace_id
                .as_ref()
                .is_some_and(|id| id.trim().is_empty())
        {
            return Err(ErrorCategory::Validation);
        }
        let snapshot = ScopedRegistrations::new(
            scope,
            registrations,
            shadowed_provider_ids,
            unlisted_provider_ids,
        )?;
        let owner = snapshot.owner.clone();
        let mut registry = self
            .registry
            .write()
            .map_err(|_| ErrorCategory::Unavailable)?;
        if !registry.active {
            return Err(ErrorCategory::Unavailable);
        }
        let before = registry.catalog_view(Some(scope));
        let layer = registry.scoped.entry(scope.clone()).or_default();
        layer.check_conflicts(&snapshot)?;
        layer.snapshots.push(snapshot);
        let change = registry.catalog_change(before, Some(scope));
        drop(registry);
        emit_catalog_change(change, Some(scope));
        Ok(ScopedAdapterHandle::new(ScopedLease {
            registry: Arc::downgrade(&self.registry),
            scope: scope.clone(),
            owner,
        }))
    }

    fn with_pinned_model(
        &self,
        scope: Option<&ModelRouteScope>,
        model: &ModelRef,
        identity: &TextProviderIdentity,
        commit: &mut dyn FnMut(),
    ) {
        ModelRegistry::with_pinned_model(self, scope, model, identity, commit);
    }
}

#[cfg(test)]
#[path = "../tests/unit/model_registry.rs"]
mod tests;
