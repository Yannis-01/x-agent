//! 工厂归属：Factory 返回本插件的描述符。

#[test]
fn descriptor_matches_crate() {
    let descriptor = codeagent_plugin_sandbox_orchestration::Factory.descriptor();
    assert_eq!(descriptor.plugin_id, "sandbox_orchestration");
    assert_eq!(descriptor.domain, "agent-permissions-and-security");
}