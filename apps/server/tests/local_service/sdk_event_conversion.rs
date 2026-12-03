use super::{TOKEN, loopback};
use cordis_rs::{FiberState, InjectSpec, Plugin, PluginRunContext, ServiceLookupError};
use core_bootstrap::LocalService;
use core_contracts::PluginId;
use core_runtime_services::sdk_event_conversion::SdkEventConversionService;
use std::{
    convert::Infallible,
    sync::{Arc, OnceLock},
};

struct Consumer {
    required: bool,
    observed: Arc<OnceLock<Option<Arc<SdkEventConversionService>>>>,
}

impl Plugin for Consumer {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ServiceLookupError;

    fn name(&self) -> &str {
        "test.sdk-event-consumer"
    }
    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, _: &()) -> InjectSpec {
        if self.required {
            InjectSpec::none().require::<SdkEventConversionService>()
        } else {
            InjectSpec::none().optional::<SdkEventConversionService>()
        }
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> Result<(), ServiceLookupError> {
        let service = match ctx.service_snapshot::<SdkEventConversionService>() {
            Ok(service) => Some(service),
            Err(ServiceLookupError::Missing { .. }) if !self.required => None,
            Err(error) => return Err(error),
        };
        self.observed.get_or_init(|| service);
        Ok(())
    }
}

#[tokio::test]
async fn only_required_consumers_start_and_share_the_event_converter() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = LocalService::open(dir.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let mut first = None;
    for (id, required) in [
        ("optional", false),
        ("required-one", true),
        ("required-two", true),
    ] {
        let observed = Arc::new(OnceLock::new());
        let handle = host
            .mount_plugin(
                PluginId::from(id),
                Consumer {
                    required,
                    observed: observed.clone(),
                },
                (),
            )
            .await
            .unwrap();
        assert_eq!(handle.state().state, FiberState::Active);
        let service = observed.get().unwrap().clone();
        assert_eq!(service.is_some(), required);
        if let (Some(previous), Some(current)) = (&first, &service) {
            assert!(Arc::ptr_eq(previous, current));
        }
        first = service;
    }
}
