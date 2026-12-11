//! 工厂归属与契约校验：Factory 返回 hypershell 的描述符，发布的服务槽是
//! 通用沙箱执行服务的名字。

#[test]
fn descriptor_matches_crate() {
    let descriptor = codeagent_plugin_hypershell::Factory.descriptor();
    assert_eq!(descriptor.plugin_id, "hypershell");
    assert_eq!(descriptor.domain, "infrastructure");
}

#[test]
fn the_service_slot_is_the_sandbox_runtime() {
    use cordis_plugin_sdk::Service;
    // 进程创建服务槽仍由本地执行器发布；本插件发布的是沙箱执行服务。
    assert_eq!(
        <sandbox_execution_contracts::SandboxRuntimeService as Service>::NAME,
        "codeagent.sandbox.runtime"
    );
}