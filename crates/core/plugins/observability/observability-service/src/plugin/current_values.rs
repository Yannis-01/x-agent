//! ITF-I16 当前值登记组件：把注册表标识解析为定义，交给核心登记，并发布服务槽。
//!
//! OTLP 关闭时宿主不提供导出 Meter；登记照常被接纳与撤销，只是不创建任何导出仪表。

use crate::current_values::{CurrentValuesCore, CurrentValuesLimits};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, ResourceError, Service};
use observability_service_contracts::registry::{
    AttributeDefinition, AttributeId, InstrumentKind, MetricId, attribute,
};
use observability_service_contracts::services::CurrentValueRegistrationService;
use observability_service_contracts::{
    CurrentValueCallback, CurrentValueStats, CurrentValues, Registration, RegistrationError,
};
use opentelemetry::metrics::Meter;
use std::{convert::Infallible, sync::Arc};

/// 发布 ITF-I16 当前值登记服务的组件；挂载输入是宿主可选提供的导出 Meter。
pub struct CurrentValuesPlugin;

impl Plugin for CurrentValuesPlugin {
    type Config = Option<Meter>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        CurrentValueRegistrationService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        meter: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let core = Arc::new(CurrentValuesCore::new(
            meter.clone(),
            context.cancellation(),
            CurrentValuesLimits::default(),
        ));
        context.provide(Arc::new(CurrentValueRegistrationService::new(
            ManagedCurrentValues { core },
        )))?;
        Ok(())
    }
}

struct ManagedCurrentValues {
    core: Arc<CurrentValuesCore>,
}

impl ManagedCurrentValues {
    fn register(
        &self,
        caller: &Context,
        requested: InstrumentKind,
        metric: MetricId,
        dimensions: &[AttributeId],
        callback: CurrentValueCallback,
    ) -> Result<Registration, RegistrationError> {
        let mut resolved: Vec<&'static AttributeDefinition> = Vec::new();
        resolved
            .try_reserve(dimensions.len())
            .map_err(|_| RegistrationError::Capacity)?;
        resolved.extend(dimensions.iter().map(|id| attribute(*id)));
        self.core
            .register(caller, metric.definition(), requested, &resolved, callback)
    }
}

impl CurrentValues for ManagedCurrentValues {
    fn register_gauge(
        &self,
        caller: &Context,
        metric: MetricId,
        dimensions: &[AttributeId],
        callback: CurrentValueCallback,
    ) -> Result<Registration, RegistrationError> {
        self.register(
            caller,
            InstrumentKind::ObservableGauge,
            metric,
            dimensions,
            callback,
        )
    }

    fn register_up_down_counter(
        &self,
        caller: &Context,
        metric: MetricId,
        dimensions: &[AttributeId],
        callback: CurrentValueCallback,
    ) -> Result<Registration, RegistrationError> {
        self.register(
            caller,
            InstrumentKind::ObservableUpDownCounter,
            metric,
            dimensions,
            callback,
        )
    }

    fn stats(&self) -> CurrentValueStats {
        self.core.stats()
    }
}
