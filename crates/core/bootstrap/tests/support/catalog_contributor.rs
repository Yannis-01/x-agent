//! Synchronous and pending catalog sources for HTTP and SSE tests.
use cordis_rs::{InjectSpec, Plugin, PluginRunContext, Service, ServiceRef};
use core_contracts::{ModelAdapter, ModelProviderInfo, ModelRef, ModelRouteScope};
use model_access_contracts::services::{
    AdapterHandle, CatalogContribution, CatalogContributor, CatalogContributorService,
    CatalogRefreshRequest, CatalogRefreshTrigger, ContributionModel, LlmRuntime,
    RefreshDisposition,
};
use serde_json::json;
use std::{
    convert::Infallible,
    io,
    sync::{Arc, Mutex},
};

pub const PROVIDER: &str = "fixture-source";
pub const MODEL: &str = "fixture-model";

pub struct FakeCatalogPlugin(pub Option<Arc<PendingSource>>);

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
        InjectSpec::none().require::<LlmRuntime>()
    }

    async fn apply(&self, ctx: PluginRunContext, (): &()) -> io::Result<()> {
        let mut sources: Vec<Arc<dyn CatalogContributor>> = vec![
            Arc::new(HiddenSource),
            Arc::new(FakeSource {
                catalog: ctx.get().map_err(io::Error::other)?,
                registration: Mutex::new(None),
            }),
        ];
        if let Some(source) = &self.0 {
            assert!(source.context.set(ctx.context().clone()).is_ok());
            sources.push(source.clone());
        }
        ctx.provide(Arc::new(CatalogContributorService(sources)))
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

/// Controlled publication, no timer or network in the contributor.
#[derive(Default)]
pub struct PendingSource {
    context: std::sync::OnceLock<cordis_rs::Context>,
    current: Mutex<Option<CatalogRefreshRequest>>,
    revision: std::sync::atomic::AtomicU64,
}
impl PendingSource {
    pub fn publish_catalog(&self) {
        self.revision.store(1, std::sync::atomic::Ordering::SeqCst);
        let event = core_contracts::ModelCatalogUpdated {
            provider_id: "first".into(),
            scope: None,
            revision: 1,
            content_sha256: "a".repeat(64),
        };
        self.context
            .get()
            .unwrap()
            .emit::<model_selection_contracts::ModelCatalogUpdatedEvent>(event)
            .unwrap();
    }

    pub fn finish(
        &self,
        phase: core_contracts::CatalogRefreshPhase,
        outcome: core_contracts::CatalogRefreshOutcome,
    ) {
        let req = self.current.lock().unwrap().clone().unwrap();
        let event = core_contracts::ModelCatalogRefreshFinished {
            refresh_id: req.refresh_id,
            scope: req.scope,
            provider_id: "first".into(),
            trigger: req.trigger,
            revision: 1,
            phase,
            outcome,
        };
        self.context
            .get()
            .unwrap()
            .emit::<model_selection_contracts::ModelCatalogRefreshFinishedEvent>(event)
            .unwrap();
    }
}
impl CatalogContributor for PendingSource {
    fn refresh(&self, req: CatalogRefreshRequest) -> RefreshDisposition {
        match req.trigger {
            CatalogRefreshTrigger::ForceRefresh => {
                *self.current.lock().unwrap() = Some(req);
                RefreshDisposition::Pending { auxiliary: true }
            }
            CatalogRefreshTrigger::ListModels => RefreshDisposition::Completed,
            _ => panic!("unrequested refresh"),
        }
    }
    fn contribute(&self, _: Option<&ModelRouteScope>) -> CatalogContribution {
        CatalogContribution {
            provider_id: "first".into(),
            top_level: [(
                "load".into(),
                json!(self.revision.load(std::sync::atomic::Ordering::SeqCst)),
            )]
            .into(),
            ..Default::default()
        }
    }
}
