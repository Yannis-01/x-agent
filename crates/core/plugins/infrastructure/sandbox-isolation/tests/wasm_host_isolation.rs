//! 通过真实 Wasmtime 验证纯计算、资源约束及导入隔离。

use codeagent_plugin_sandbox_isolation::wasm_host::{
    HostError, ResourceKind, WasmHost, WasmLimits,
};
use std::time::Duration;

fn module(text: &str) -> Vec<u8> {
    wat::parse_str(text).unwrap()
}

#[test]
fn pure_export_executes_in_a_fresh_instance() {
    let host = WasmHost::new(WasmLimits::default()).unwrap();
    let plugin = host
        .load(&module(
            r#"(module
                (global $last (mut i64) (i64.const 1))
                (func (export "calculate") (param i64) (result i64)
                    global.get $last local.get 0 i64.add
                    i64.const 100 global.set $last))"#,
        ))
        .unwrap();
    assert_eq!(plugin.invoke_i64("calculate", 3).unwrap(), 4);
    assert_eq!(plugin.invoke_i64("calculate", 6).unwrap(), 7);
}

#[test]
fn invalid_modules_and_abi_mismatches_are_classified() {
    let host = WasmHost::new(WasmLimits::default()).unwrap();
    assert!(matches!(
        host.load(b"invalid data"),
        Err(HostError::InvalidModule(_))
    ));
    let plugin = host
        .load(&module(
            r#"(module (func (export "wrong") (result i32) i32.const 1))"#,
        ))
        .unwrap();
    assert!(matches!(
        plugin.invoke_i64("wrong", 1),
        Err(HostError::ExportMismatch(_))
    ));
    assert!(matches!(
        plugin.invoke_i64("absent", 1),
        Err(HostError::ExportMismatch(_))
    ));
}

#[test]
fn denies_every_import_before_instantiating_the_module() {
    let host = WasmHost::new(WasmLimits::default()).unwrap();
    for (module_name, import_name) in [
        ("wasi_snapshot_preview1", "fd_write"),
        ("wasi:sockets/tcp", "connect"),
        ("codeagent", "spawn_process"),
    ] {
        let bytes = module(&format!(
            r#"(module (import "{module_name}" "{import_name}" (func)))"#
        ));
        assert!(matches!(host.load(&bytes), Err(HostError::ImportsDenied)));
    }
}

#[test]
fn fuel_exhaustion_traps_and_releases_the_invocation_slot() {
    let host = WasmHost::new(WasmLimits {
        fuel: 500,
        max_concurrent_invocations: 1,
        ..WasmLimits::default()
    })
    .unwrap();
    let plugin = host
        .load(&module(
            r#"(module
                (func (export "forever") (param i64) (result i64)
                    (loop $spin br $spin) i64.const 0)
                (func (export "ready") (param i64) (result i64) local.get 0))"#,
        ))
        .unwrap();
    assert!(matches!(
        plugin.invoke_i64("forever", 0),
        Err(HostError::ResourceExhausted(ResourceKind::Fuel))
    ));
    assert_eq!(plugin.invoke_i64("ready", 42).unwrap(), 42);
}

#[test]
fn limits_number_of_memories_and_tables_before_instantiation() {
    let host = WasmHost::new(WasmLimits::default()).unwrap();
    assert!(matches!(
        host.load(&module("(module (memory 0) (memory 0))")),
        Err(HostError::ResourceExhausted(ResourceKind::Memory))
    ));
    assert!(matches!(
        host.load(&module("(module (table 1 funcref) (table 1 funcref))")),
        Err(HostError::ResourceExhausted(ResourceKind::Table))
    ));
}

#[test]
fn linear_memory_limit_applies_to_initial_pages_and_growth() {
    let host = WasmHost::new(WasmLimits {
        max_memory_bytes: 65_536,
        ..WasmLimits::default()
    })
    .unwrap();
    let too_large = host
        .load(&module(
            r#"(module (memory 2) (func (export "test") (param i64) (result i64) i64.const 0))"#,
        ))
        .unwrap();
    assert!(matches!(
        too_large.invoke_i64("test", 0),
        Err(HostError::ResourceExhausted(ResourceKind::Memory))
    ));
    let module = host
        .load(&module(
            r#"(module (memory 1)
            (func (export "grow") (param i64) (result i64)
                i32.const 1 memory.grow i64.extend_i32_s))"#,
        ))
        .unwrap();
    assert!(matches!(
        module.invoke_i64("grow", 0),
        Err(HostError::ResourceExhausted(ResourceKind::Memory))
    ));
}

#[test]
fn wall_clock_deadline_interrupts_guest_start_function() {
    let limits = WasmLimits {
        fuel: u64::MAX,
        invocation_timeout: Duration::from_millis(40),
        ..WasmLimits::default()
    };
    let host = WasmHost::new(limits).unwrap();
    let plugin = host
        .load(&module(
            r#"(module (func $init (loop $spin br $spin)) (start $init)
            (func (export "run") (param i64) (result i64) i64.const 0))"#,
        ))
        .unwrap();
    assert!(matches!(
        plugin.invoke_i64("missing", 0),
        Err(HostError::ExportMismatch(_))
    ));
    assert!(matches!(
        plugin.invoke_i64("run", 0),
        Err(HostError::ResourceExhausted(ResourceKind::Deadline))
    ));
}
