//! WASI 运行观测取自当前装载的确切包，不探测来宾或消费业务配额。

use super::{WasiOnline, WasiSnapshot};
use codeagent_plugin_extension_management::{PluginPackagePin, RuntimeBreakerState};
use codeagent_plugin_sandbox_isolation::wasm_host::{ResourceKind, WasiRuntimeHealth};
use serde::Serialize;
use tokio::time::Instant;

#[derive(Serialize)]
pub(crate) struct WasiHealthView {
    managed: bool,
    state: &'static str,
    exhausted_resource: Option<&'static str>,
    #[serde(skip)]
    missing_optional_services: usize,
}

impl WasiHealthView {
    pub(crate) fn state(&self) -> &'static str {
        self.state
    }

    pub(in crate::service) fn missing_optional_services(&self) -> usize {
        self.missing_optional_services
    }

    pub(super) fn without_instance(managed: bool, selected: bool) -> Self {
        Self {
            managed,
            state: if selected {
                "unavailable"
            } else {
                "not_selected"
            },
            exhausted_resource: None,
            missing_optional_services: 0,
        }
    }
}

impl WasiOnline {
    pub(crate) fn observe_fixed(&self, id: &str) -> Option<(PluginPackagePin, WasiHealthView)> {
        let routes = self.routes.lock().ok()?;
        let route = routes.get(id)?;
        let active = route.active.as_ref().filter(|_| !route.managed)?;
        Some((active.pin.clone()?, active.observe(false)))
    }

    /// 只枚举当前装配中固定的版本，插件安装库不会进入主动检查目标。
    pub(crate) fn observe_fixed_batch(
        &self,
        limit: usize,
    ) -> (Vec<(String, PluginPackagePin, WasiHealthView)>, bool) {
        let Ok(routes) = self.routes.lock() else {
            return (Vec::new(), true);
        };
        let mut fixed = routes.iter().filter_map(|(id, route)| {
            let active = route.active.as_ref().filter(|_| !route.managed)?;
            Some((id, active.pin.as_ref()?, active))
        });
        let selected = fixed
            .by_ref()
            .take(limit)
            .map(|(id, pin, active)| (id.clone(), pin.clone(), active.observe(false)))
            .collect();
        (selected, fixed.next().is_some())
    }
}

impl WasiSnapshot {
    pub(super) fn package_health(&self) -> Option<&WasiRuntimeHealth> {
        self.tools
            .package_health()
            .or_else(|| self.memory.as_ref()?.package_health())
    }

    pub(super) fn exhausted_resource(&self) -> Option<ResourceKind> {
        self.tools
            .exhausted_resource()
            .or_else(|| self.memory.as_ref()?.exhausted_resource())
    }

    pub(super) fn breaker_closed(&self) -> bool {
        self.package_health()
            .and_then(|health| health.report(Instant::now().into_std()))
            .is_some_and(|report| report.breaker == RuntimeBreakerState::Closed)
    }

    pub(super) fn ready_for_dispatch(&self) -> bool {
        !self.is_stopped() && self.exhausted_resource().is_none() && self.breaker_closed()
    }

    pub(super) fn observe(&self, managed: bool) -> WasiHealthView {
        if self.is_stopped() {
            return WasiHealthView::without_instance(managed, true);
        }
        // 一份装载快照属于同一已验签包。该包的全部能力共享首个真实超限原因。
        let exhausted_resource = self.exhausted_resource().and_then(resource_label);
        let state = if exhausted_resource.is_some() {
            "unhealthy"
        } else if self.breaker_closed() {
            "ready"
        } else {
            "unavailable"
        };
        WasiHealthView {
            managed,
            state,
            exhausted_resource,
            // 缺失可选服务属于就绪实例的装配结果，不覆盖封存或不可用状态。
            missing_optional_services: if state == "ready" {
                self.missing_optional_services
            } else {
                0
            },
        }
    }
}

fn resource_label(resource: ResourceKind) -> Option<&'static str> {
    Some(match resource {
        ResourceKind::Fuel => "fuel",
        ResourceKind::Memory => "memory",
        ResourceKind::Table => "table",
        ResourceKind::MessageBytes => "message_bytes",
        ResourceKind::Deadline => "deadline",
        ResourceKind::ModuleBytes | ResourceKind::Concurrency => return None,
    })
}
