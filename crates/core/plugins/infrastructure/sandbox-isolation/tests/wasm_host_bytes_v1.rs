//! 通过真实 Core Wasm 执行版本化字节 ABI。

use codeagent_plugin_sandbox_isolation::wasm_host::{
    HostError, ResourceKind, WasmHost, WasmLimits,
};

fn module(body: &str) -> Vec<u8> {
    wat::parse_str(format!("(module {body})")).unwrap()
}

const ECHO: &str = r#"
    (memory (export "memory") 1)
    (func (export "codeagent-alloc-v1") (param i32) (result i32) i32.const 0)
    (func (export "codeagent-invoke-v1") (param i32 i32) (result i32 i32)
        local.get 0 local.get 1)
"#;

#[test]
fn versioned_binary_calls_preserve_opaque_bytes_and_empty_payloads() {
    let host = WasmHost::new(WasmLimits::default()).unwrap();
    let plugin = host.load_bytes_v1(&module(ECHO)).unwrap();
    assert_eq!(plugin.invoke(&[0, 255, 128, 1]).unwrap(), [0, 255, 128, 1]);
    assert!(plugin.invoke(&[]).unwrap().is_empty());
}

#[test]
fn typed_load_checks_exports_and_preserves_import_isolation() {
    let host = WasmHost::new(WasmLimits::default()).unwrap();
    let wrong_signature = ECHO
        .replace("(result i32 i32)", "(result i64 i64)")
        .replace("local.get 0 local.get 1", "i64.const 0 i64.const 0");
    assert!(matches!(
        host.load_bytes_v1(&module(&wrong_signature)),
        Err(HostError::ExportMismatch(_))
    ));
    for (namespace, name) in [
        ("wasi_snapshot_preview1", "path_open"),
        ("wasi:sockets/tcp", "connect"),
        ("codeagent", "spawn_process"),
    ] {
        let source = format!(r#"(import "{namespace}" "{name}" (func)) {ECHO}"#);
        assert!(matches!(
            host.load_bytes_v1(&module(&source)),
            Err(HostError::ImportsDenied)
        ));
    }
}

#[test]
fn input_output_limits_and_guest_pointer_checks_precede_allocation() {
    let host = WasmHost::new(WasmLimits::default()).unwrap();
    let echo = host.load_bytes_v1(&module(ECHO)).unwrap();
    let oversized = vec![0; 1024 * 1024 + 1];
    assert!(matches!(
        echo.invoke(&oversized),
        Err(HostError::ResourceExhausted(ResourceKind::MessageBytes))
    ));

    let output = ECHO.replace("local.get 0 local.get 1", "i32.const 0 i32.const 1048577");
    let plugin = host.load_bytes_v1(&module(&output)).unwrap();
    assert!(matches!(
        plugin.invoke(b"valid"),
        Err(HostError::ResourceExhausted(ResourceKind::MessageBytes))
    ));

    let bad_return = ECHO.replace("local.get 0 local.get 1", "i32.const -1 i32.const 2");
    let plugin = host.load_bytes_v1(&module(&bad_return)).unwrap();
    assert!(matches!(
        plugin.invoke(b"valid"),
        Err(HostError::InvalidGuestMemory)
    ));

    let bad_allocation = ECHO.replace("i32.const 0", "i32.const 65535");
    let plugin = host.load_bytes_v1(&module(&bad_allocation)).unwrap();
    assert!(matches!(
        plugin.invoke(b"valid"),
        Err(HostError::InvalidGuestMemory)
    ));

    let full_memory = ECHO.replace(r#"(export "memory") 1"#, r#"(export "memory") 16"#);
    let plugin = host.load_bytes_v1(&module(&full_memory)).unwrap();
    assert_eq!(
        plugin.invoke(&oversized[..1024 * 1024]).unwrap().len(),
        1024 * 1024
    );
}

#[test]
fn guest_allocator_uses_call_fuel_and_releases_the_permit_on_failure() {
    let host = WasmHost::new(WasmLimits {
        fuel: 500,
        max_concurrent_invocations: 1,
        ..WasmLimits::default()
    })
    .unwrap();
    let allocator = ECHO.replace(
        "(param i32) (result i32) i32.const 0",
        "(param i32) (result i32)
            local.get 0
            if (loop $spin br $spin) end
            i32.const 0",
    );
    let plugin = host.load_bytes_v1(&module(&allocator)).unwrap();
    assert!(matches!(
        plugin.invoke(b"spin"),
        Err(HostError::ResourceExhausted(ResourceKind::Fuel))
    ));
    assert!(plugin.invoke(&[]).unwrap().is_empty());
}

#[test]
fn guest_allocator_cannot_grow_past_the_store_memory_budget() {
    let host = WasmHost::new(WasmLimits {
        max_memory_bytes: 65_536,
        ..WasmLimits::default()
    })
    .unwrap();
    let allocator = ECHO.replace(
        "(param i32) (result i32) i32.const 0",
        "(param i32) (result i32)
            i32.const 1 memory.grow drop i32.const 0",
    );
    let plugin = host.load_bytes_v1(&module(&allocator)).unwrap();
    assert!(matches!(
        plugin.invoke(b"grow"),
        Err(HostError::ResourceExhausted(ResourceKind::Memory))
    ));
}
