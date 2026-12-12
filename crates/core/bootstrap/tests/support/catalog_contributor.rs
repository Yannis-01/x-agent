use cordis_rs::{InjectSpec, Plugin, PluginRunContext, Service, ServiceRef};
use core_contracts::{ModelAdapter, ModelProviderInfo, ModelRef, ModelRouteScope};
use core_runtime_services::event_scopes::{EventScopeBinding, EventScopesService};
use model_access_contracts::services::{
    AdapterHandle, CatalogContribution, CatalogContributor, CatalogContributorService,
    ContributionModel, LlmRuntime,
};
use serde_json::json;
use std::{
    convert::Infallible,
    io,
    sync::{Arc, Mutex},
};

pub const PROVIDER: &str = "fixture-source";
pub const MODEL: &str = "fixture-model";

pub struct FakeCatalogPlugin;

impl Plugin for FakeCatalogPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        CatalogContributorService::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none()
            .require::<LlmRuntime>()
            .require::<EventScopesService>()
    }

    async fn apply(&self, ctx: PluginRunContext, (): &()) -> io::Result<()> {
        let event_scope = ctx
            .get::<EventScopesService>()
            .map_err(io::Error::other)?
            .call(|scopes, _| scopes.0.process())
            .map_err(io::Error::other)?;
        ctx.provide(Arc::new(CatalogContributorService(vec![
            Arc::new(HiddenSource),
            Arc::new(FakeSource {
                catalog: ctx.get().map_err(io::Error::other)?,
                registration: Mutex::new(None),
                event_scope,
            }),
        ])))
        .map_err(io::Error::other)?;
        Ok(())
    }
}

struct HiddenSource;

impl CatalogContributor for HiddenSource {
    fn contribute(&self, _: Option<&ModelRouteScope>) -> CatalogContribution {
        CatalogContribution {
            provider_id: "missing".into(),
            top_level: [("hidden_status".into(), json!(true))].into(),
            ..Default::default()
        }
    }
}

struct FakeSource {
    catalog: ServiceRef<LlmRuntime>,
    registration: Mutex<Option<AdapterHandle>>,
    event_scope: EventScopeBinding,
}

impl CatalogContributor for FakeSource {
    fn refresh_if_cold(&self, scope: Option<&ModelRouteScope>, force: bool) {
        assert!(scope.is_none());
        if !force {
            return;
        }
        let mut registration = self.registration.lock().unwrap();
        if registration.is_some() {
            return;
        }

        *registration = Some(
            self.catalog
                .call(|catalog, _| {
                    let adapter = catalog
                        .resolve(&ModelRef {
                            provider_id: Some("first".into()),
                            model_id: "model-a".into(),
                        })
                        .unwrap();
                    catalog
                        .register_adapter(
                            ModelProviderInfo {
                                id: PROVIDER.into(),
                                name: "Fixture source".into(),
                                models: vec![MODEL.into()],
                                default_model: MODEL.into(),
                            },
                            [(MODEL.into(), Arc::new(adapter) as Arc<dyn ModelAdapter>)].into(),
                        )
                        .unwrap()
                })
                .unwrap(),
        );
        drop(registration);
        self.event_scope
            .publish_catalog_updated(
                "fixture-catalog-source:1".into(),
                time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
            )
            .unwrap();
    }

    fn contribute(&self, _: Option<&ModelRouteScope>) -> CatalogContribution {
        CatalogContribution {
            provider_id: PROVIDER.into(),
            top_level: [
                ("catalog_status".into(), json!("ready")),
                ("default".into(), json!("reserved")),
            ]
            .into(),
            models: [
                (
                    MODEL.into(),
                    ContributionModel {
                        max_context_tokens: Some(4096.0),
                        max_input_tokens: Some(3072.0),
                        fields: [
                            ("load".into(), json!(2)),
                            ("max_context_tokens".into(), json!(1)),
                        ]
                        .into(),
                    },
                ),
                ("missing".into(), ContributionModel::default()),
            ]
            .into(),
        }
    }
}
