use super::*;
use codeagent_plugin_agent_runtime::v1::agent_loop::EmptyToolGateway;
use codeagent_plugin_cac_llm::{CatalogConfig, CatalogPlugin, ProviderRegistration};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use core_contracts::ModelRef;
use std::collections::BTreeMap;

#[tokio::test]
async fn catalog_dispatch_can_use_old_bindings_but_never_substitutes_an_explicit_model() {
    let model = ModelRef {
        provider_id: Some("fixture".into()),
        model_id: "model".into(),
    };
    let provider =
        LoopbackModelProvider::new("127.0.0.1:1".parse().unwrap(), "model", Some("fixture"))
            .unwrap();
    let mut runtime = crate::service::builtin_runtime::BuiltinRuntime::new();
    let catalog = runtime
        .mount_service::<_, LlmRuntime>(
            CatalogPlugin::default(),
            CatalogConfig {
                default: model.clone(),
                providers: vec![ProviderRegistration {
                    id: model.provider_id.clone().unwrap(),
                    name: "Fixture".into(),
                    models: BTreeMap::from([(model.model_id.clone(), provider)]),
                }],
            },
        )
        .await
        .unwrap();
    let identity = catalog
        .resolve(&model)
        .unwrap()
        .approval_provider_identity()
        .unwrap();
    let mut pin = TurnProviderBinding {
        plugin_id: identity.plugin_id.into_owned(),
        plugin_version: identity.plugin_version.into_owned(),
        config_digest: hex::encode(identity.config_digest),
        model: None,
    };
    let dispatch = CatalogDispatch {
        catalog: &catalog,
        gateway: &EmptyToolGateway,
        checkpoint_key: None,
        memory_retrieval_enabled: false,
    };
    assert!(dispatch.provider(None, Some(&pin)).is_some());
    pin.model = Some(ModelRef {
        model_id: "missing".into(),
        ..model
    });
    assert!(dispatch.provider(None, Some(&pin)).is_none());
}
