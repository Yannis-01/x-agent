//! 并发额度由同一个宿主中的所有模块共享。

use super::*;
use std::time::Duration;

#[test]
fn concurrent_modules_share_the_same_permit_budget() {
    let host = WasmHost::new(WasmLimits {
        max_concurrent_invocations: 1,
        ..WasmLimits::default()
    })
    .unwrap();
    let bytes = wat::parse_str(
        r#"(module (func (export "identity") (param i64) (result i64) local.get 0))"#,
    )
    .unwrap();
    let plugin = host.load(&bytes).unwrap();
    let in_flight = host.runtime.acquire().unwrap();
    assert!(matches!(
        plugin.invoke_i64("identity", 10),
        Err(HostError::ResourceExhausted(ResourceKind::Concurrency)),
    ));
    drop(in_flight);
    assert_eq!(plugin.invoke_i64("identity", 10).unwrap(), 10);
}

#[test]
fn repeated_loads_share_the_signed_version_concurrency_budget() {
    let host = WasmHost::new(WasmLimits {
        max_concurrent_invocations: 2,
        ..WasmLimits::default()
    })
    .unwrap();
    let bytes = wat::parse_str(
        r#"(module
            (memory (export "memory") 1)
            (func (export "codeagent-alloc-v1") (param i32) (result i32) i32.const 0)
            (func (export "codeagent-invoke-v1") (param i32 i32) (result i32 i32)
                local.get 0 local.get 1))"#,
    )
    .unwrap();
    let identity =
        codeagent_plugin_extension_management::PluginIdentity::new("example.echo", "1.0.0");
    let limits = WasmLimits {
        max_concurrent_invocations: 1,
        ..host.limits()
    };
    let load = || {
        let mut plugin = host.load_bytes_v1(&bytes).unwrap();
        let budget = host
            .package_budgets
            .get(&identity, "fixture-package-digest")
            .unwrap();
        plugin.0.restrict(limits, budget);
        plugin
    };
    let first = load();
    let second = load();
    assert!(matches!(
        first.0.with_instance(|_, _| second.invoke(b"data")),
        Err(HostError::ResourceExhausted(ResourceKind::Concurrency))
    ));
    assert_eq!(second.invoke(b"data").unwrap(), b"data");
}

#[test]
fn a_finished_guest_is_not_sealed_if_host_finalization_crosses_the_deadline() {
    let limits = WasmLimits {
        invocation_timeout: Duration::from_millis(150),
        ..WasmLimits::default()
    };
    let host = WasmHost::new(limits).unwrap();
    let identity = codeagent_plugin_extension_management::PluginIdentity::new("fixture", "1.0.0");
    let budget = host
        .package_budgets
        .get(&identity, "fixture-digest")
        .unwrap();
    let probe = WasiProbeExecution::default();
    let result = host.runtime.with_store(
        limits,
        Some(&budget),
        InvocationFence {
            deadline: Some(Instant::now() + Duration::from_secs(2)),
            probe: Some(probe.clone()),
            ..InvocationFence::default()
        },
        StoreResources::new(limits.max_memory_bytes),
        |resources| resources,
        |_, deadline| {
            assert!(probe.begin(deadline));
            probe.finish(deadline);
            // 模拟来宾已经退出，但宿主尚未完成最终期限检查。
            std::thread::sleep(
                deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(5),
            );
            Ok(())
        },
    );
    assert_eq!(
        result,
        Err(HostError::ResourceExhausted(ResourceKind::Deadline))
    );
    assert_eq!(budget.exhausted_resource(), None);
}
