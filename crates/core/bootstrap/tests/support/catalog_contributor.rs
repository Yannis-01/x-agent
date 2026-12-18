//! 模拟目录贡献源：`refresh_if_cold` 强刷时把 fixture 接入登记进 LlmRuntime。
//! 原先它还通过 `publish_catalog_updated` 直写 CatalogUpdated；该事件没有
//! 生产写入方，直写口已随 SSE 死代码封门删除，本脚手架随之只保留目录登记职责。

use cordis_rs::{InjectSpec, Plugin, PluginRunContext, Service, ServiceRef};
use core_contracts::{ModelAdapter, ModelProviderInfo, ModelRef, ModelRouteScope};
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
        InjectSpec::none().require::<LlmRuntime>()
    }

    async fn apply(&self, ctx: PluginRunContext, (): &()) -> io::Result<()> {
        ctx.provide(Arc::new(CatalogContributorService(vec![
            Arc::new(HiddenSource),
            Arc::new(FakeSource {
                catalog: ctx.get().map_err(io::Error::other)?,
                registration: Mutex::new(None),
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
