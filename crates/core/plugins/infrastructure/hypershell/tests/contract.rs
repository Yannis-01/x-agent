//! 工厂归属与契约校验（骨架）。
//!
//! 登记进插件目录后：Factory::descriptor 返回 sandbox 域 hypershell 条目；
//! 拒绝挂载属于其他逻辑插件的组件；提供的 Service 名与
//! local-subprocess-executor 一致（同名槽、由 bootstrap 二选一）。

#[test]
fn descriptor_matches_crate() {
    let descriptor = codeagent_plugin_hypershell::Factory.descriptor();
    assert_eq!(descriptor.plugin_id, "hypershell");
    assert_eq!(descriptor.domain, "infrastructure");
}

#[test]
fn service_name_is_the_shared_subprocess_slot() {
    use subprocess_contracts::SubprocessExecutorService;
    // 同名替换语义：与 local-subprocess-executor 发布同一个服务槽。
    assert_eq!(
        <SubprocessExecutorService as cordis_plugin_sdk::Service>::NAME,
        "codeagent.process.subprocess"
    );
}
