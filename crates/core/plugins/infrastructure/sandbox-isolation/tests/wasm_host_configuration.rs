//! 宿主在启动和编译前拒绝不可执行的资源配置。

use codeagent_plugin_sandbox_isolation::wasm_host::{
    HostError, ResourceKind, WasmHost, WasmLimits,
};
use std::time::Duration;

#[test]
fn zero_limits_are_invalid() {
    let defaults = WasmLimits::default();
    for limits in [
        WasmLimits {
            fuel: 0,
            ..defaults
        },
        WasmLimits {
            max_module_bytes: 0,
            ..defaults
        },
        WasmLimits {
            max_memory_bytes: 0,
            ..defaults
        },
        WasmLimits {
            max_concurrent_invocations: 0,
            ..defaults
        },
        WasmLimits {
            invocation_timeout: Duration::ZERO,
            ..defaults
        },
    ] {
        assert!(matches!(
            WasmHost::new(limits),
            Err(HostError::InvalidLimits)
        ));
    }
}

#[test]
fn oversized_module_is_rejected_before_compilation() {
    let host = WasmHost::new(WasmLimits {
        max_module_bytes: 8,
        ..WasmLimits::default()
    })
    .unwrap();
    assert!(matches!(
        host.load(&[0; 9]),
        Err(HostError::ResourceExhausted(ResourceKind::ModuleBytes))
    ));
}
