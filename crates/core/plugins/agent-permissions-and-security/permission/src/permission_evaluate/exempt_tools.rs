//! 权限豁免登记表：工具插件在装配时登记，权限判断前按调用资料查表。
//!
//! 登记键是工具注册时的来源标识，不是模型可填的工具名。同一来源整源豁免时，该来源
//! 下的所有工具都豁免；按名登记时只豁免列出的工具。登记句柄持有来源的身份，注销时
//! 只移除该句柄对应的登记。

use permission_contracts::{ManagePermissionExemptTools, PermissionExemptRegistration};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};
use tool_execution_contracts::{ToolName, ToolSourceId};

#[derive(Default)]
struct State {
    entries: Vec<Entry>,
}

struct Entry {
    source: ToolSourceId,
    tools: Option<BTreeSet<ToolName>>,
    identity: Arc<()>,
}

/// 权限插件持有的豁免登记表实现。
#[derive(Clone, Default)]
pub struct ExemptToolRegistry {
    state: Arc<Mutex<State>>,
}

impl ExemptToolRegistry {
    /// 创建一张空表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 经 Cordis 服务引用查询豁免登记表；服务不可用时按未登记处理。
    pub fn cordis(
        service: cordis_plugin_sdk::ServiceRef<permission_contracts::PermissionExemptToolsService>,
    ) -> Arc<dyn ManagePermissionExemptTools> {
        Arc::new(CordisExemptToolQuery(service))
    }
}

impl ManagePermissionExemptTools for ExemptToolRegistry {
    fn register(
        &self,
        source: ToolSourceId,
        tools: Option<Vec<ToolName>>,
    ) -> PermissionExemptRegistration {
        let identity = Arc::new(());
        let entry = Entry {
            source,
            tools: tools.map(|tools| tools.into_iter().collect()),
            identity: identity.clone(),
        };
        if let Ok(mut state) = self.state.lock() {
            state.entries.push(entry);
        }
        PermissionExemptRegistration::from_arc(identity)
    }

    fn unregister(&self, registration: &PermissionExemptRegistration) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state
            .entries
            .retain(|entry| !Arc::ptr_eq(&entry.identity, registration.as_arc()));
    }

    fn is_exempt(&self, source: &ToolSourceId, name: &ToolName) -> bool {
        let Ok(state) = self.state.lock() else {
            return false;
        };
        state.entries.iter().any(|entry| {
            &entry.source == source
                && entry
                    .tools
                    .as_ref()
                    .is_none_or(|tools| tools.contains(name))
        })
    }
}

/// 经 Cordis 服务引用查询豁免登记表的适配器；服务不可用时按未登记处理。
pub struct CordisExemptToolQuery(cordis_plugin_sdk::ServiceRef<permission_contracts::PermissionExemptToolsService>);

impl CordisExemptToolQuery {
    /// 用权限插件发布的服务引用创建查询器。
    pub fn new(
        service: cordis_plugin_sdk::ServiceRef<permission_contracts::PermissionExemptToolsService>,
    ) -> Self {
        Self(service)
    }
}

impl ManagePermissionExemptTools for CordisExemptToolQuery {
    fn register(
        &self,
        source: ToolSourceId,
        tools: Option<Vec<ToolName>>,
    ) -> PermissionExemptRegistration {
        self.0
            .call(|service, _| service.register(source, tools))
            .unwrap_or_else(|_| PermissionExemptRegistration::new())
    }
    fn unregister(&self, registration: &PermissionExemptRegistration) {
        let _ = self.0.call(|service, _| service.unregister(registration));
    }
    fn is_exempt(&self, source: &ToolSourceId, name: &ToolName) -> bool {
        self.0
            .call(|service, _| service.is_exempt(source, name))
            .unwrap_or(false)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/permission_evaluate/exempt_tools.rs"]
mod tests;
