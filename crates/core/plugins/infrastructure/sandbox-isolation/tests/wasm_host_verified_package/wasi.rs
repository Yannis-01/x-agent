//! 使用真实签名的组件验证 WASI 权限边界和调用限额。

use super::*;
use codeagent_plugin_sandbox_isolation::wasm_host::WasiProfile;
use core_contracts::CancellationToken;

pub(super) const COMPONENT: &str = r#"
    (component
      (import "wasi:cli/environment@0.2.0" (instance $environment
        (export "get-environment" (func (result (list (tuple string string)))))))
      (core module $memory-module
        (memory (export "memory") 1)
        (func (export "allocate") (param i32 i32 i32 i32) (result i32) i32.const 128))
      (core instance $memory-instance (instantiate $memory-module))
      (alias core export $memory-instance "memory" (core memory $memory))
      (alias core export $memory-instance "allocate" (core func $allocate))
      (alias export $environment "get-environment" (func $get-environment))
      (core func $environment-call
        (canon lower (func $get-environment) (memory $memory) (realloc $allocate)))
      (core module $guest
        (import "host" "memory" (memory 1))
        (import "host" "get-environment" (func $read-environment (param i32)))
        (func (export "invoke") (param i32 i32) (result i32)
          i32.const 0
          call $read-environment
          i32.const 4
          i32.load
          if unreachable end
          i32.const 8 local.get 0 i32.store
          i32.const 12 local.get 1 i32.store
          i32.const 8))
      (core instance $guest-instance (instantiate $guest (with "host" (instance
        (export "memory" (memory $memory))
        (export "get-environment" (func $environment-call))))))
      (alias core export $guest-instance "invoke" (core func $invoke))
      (func (export "codeagent-invoke-v1") (param "input" (list u8)) (result (list u8))
        (canon lift (core func $invoke) (memory $memory) (realloc $allocate))))
"#;

fn package(source: &str, protocol: &str, permissions: &str, fuel: u64) -> VerifiedPluginPackage {
    signed_artifact(
        wat::parse_str(source).unwrap(),
        "wasm",
        protocol,
        permissions,
        65_536,
        fuel,
        "",
    )
}

fn compatible(protocol: &str) -> HostCompatibility {
    HostCompatibility::new("1.0.0", "test-platform", protocol).unwrap()
}

#[test]
fn only_explicit_empty_environment_is_available_to_a_wasi_component() {
    let host = WasmHost::new(WasmLimits::default()).unwrap();
    let package = package(COMPONENT, "codeagent.v1.worker", "", 1_000_000);
    let plugin = host
        .load_verified_component(
            &package,
            &compatible("codeagent.v1.worker"),
            &capability(),
            WasiProfile::EmptyEnvironment,
        )
        .unwrap();
    assert_eq!(plugin.identity().plugin_id, "example.echo");
    let context = CancellationToken::new();
    let deadline = Instant::now() + Duration::from_secs(1);
    assert_eq!(plugin.invoke(b"test", deadline, &context).unwrap(), b"test");
    context.cancel();
    assert_eq!(
        plugin.invoke(b"test", deadline, &context),
        Err(HostError::Cancelled)
    );
}

#[test]
fn denies_undeclared_wasi_interfaces_and_external_permissions() {
    let host = WasmHost::new(WasmLimits::default()).unwrap();
    let check = |source: &str, protocol: &str, permissions: &str| {
        host.load_verified_component(
            &package(source, protocol, permissions, 1_000_000),
            &compatible(protocol),
            &capability(),
            WasiProfile::EmptyEnvironment,
        )
    };
    for name in [
        "wasi:filesystem/preopens@0.2.0",
        "wasi:sockets/network@0.2.0",
        "wasi:clocks/wall-clock@0.2.0",
        "wasi:random/random@0.2.0",
    ] {
        let source = COMPONENT.replacen(
            "(component",
            &format!("(component (import \"{name}\" (instance))"),
            1,
        );
        assert!(matches!(
            check(source.as_str(), "codeagent.v1.worker", ""),
            Err(HostError::ImportsDenied)
        ));
    }
    assert!(matches!(
        check(
            COMPONENT,
            "codeagent.v1.worker",
            "permissions:\n  network_allow: [127.0.0.1]"
        ),
        Err(HostError::PackagePermissionsDenied)
    ));
    assert!(matches!(
        check(COMPONENT, "codeagent.v1.wasm", ""),
        Err(HostError::PackageRuntimeMismatch)
    ));
}

#[test]
fn fuel_limit_marks_the_package_unhealthy_without_running_the_next_call() {
    let host = WasmHost::new(WasmLimits::default()).unwrap();
    let package = package(
        &COMPONENT.replace("call $read-environment", "drop (loop $again br $again)"),
        "codeagent.v1.worker",
        "",
        100_000,
    );
    let load = || {
        host.load_verified_component(
            &package,
            &compatible("codeagent.v1.worker"),
            &capability(),
            WasiProfile::EmptyEnvironment,
        )
    };
    let plugin = load().unwrap();
    let context = CancellationToken::new();
    let deadline = Instant::now() + Duration::from_secs(1);
    assert_eq!(
        plugin.invoke(b"test", deadline, &context),
        Err(HostError::ResourceExhausted(ResourceKind::Fuel))
    );
    let subsequent = load().unwrap();
    assert_eq!(
        subsequent.invoke(b"test", deadline, &context),
        Err(HostError::Unhealthy)
    );
}

#[test]
fn lifts_the_response_before_the_component_post_return_reuses_its_buffer() {
    let host = WasmHost::new(WasmLimits::default()).unwrap();
    let source = COMPONENT
        .replace(
            "(func (export \"invoke\")",
            "(func (export \"cleanup\") (param i32) i32.const 128 i32.const 0 i32.store)\n(func (export \"invoke\")",
        )
        .replace(
            "(func (export \"codeagent-invoke-v1\")",
            "(alias core export $guest-instance \"cleanup\" (core func $cleanup))\n(func (export \"codeagent-invoke-v1\")",
        )
        .replace(
            "(canon lift (core func $invoke) (memory $memory) (realloc $allocate))",
            "(canon lift (core func $invoke) (memory $memory) (realloc $allocate) (post-return $cleanup))",
        );
    let package = package(&source, "codeagent.v1.worker", "", 100_000);
    let component = host
        .load_verified_component(
            &package,
            &compatible("codeagent.v1.worker"),
            &capability(),
            WasiProfile::EmptyEnvironment,
        )
        .unwrap();
    assert_eq!(
        component
            .invoke(
                b"data",
                Instant::now() + Duration::from_secs(1),
                &CancellationToken::new()
            )
            .unwrap(),
        b"data",
    );
}
