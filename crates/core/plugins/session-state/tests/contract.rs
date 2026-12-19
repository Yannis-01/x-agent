//! 根级插件在清单、服务和 Cordis 中使用同一个逻辑标识。
use codeagent_plugin_session_state::{DESCRIPTOR, PLUGIN_ID, SessionStatePlugin};
use cordis_plugin_sdk::{Plugin, Service};
use session_state_contracts::SessionStateService;

/// 目录身份与装配入口不允许分别漂移。
#[test]
fn catalog_identity_matches_the_published_service() {
    assert_eq!(SessionStatePlugin.name(), SessionStateService::NAME);
    assert_eq!(PLUGIN_ID, SessionStateService::NAME);
    assert_eq!(DESCRIPTOR.domain, "session-state");
    assert_eq!(
        DESCRIPTOR.crate_name,
        Some("codeagent_plugin_session_state")
    );
}
