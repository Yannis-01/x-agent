//! 用同一个签名包复验两种 ABI 的封存和调用边界。

use super::*;
use codeagent_plugin_sandbox_isolation::wasm_host::{
    VerifiedWasiComponent, VerifiedWasmPlugin, WasiProfile,
};
use core_contracts::CancellationToken;

const BURN: &str = r#"(local $steps i32)
    i32.const 400 local.set $steps
    (loop $burn local.get $steps i32.const 1 i32.sub local.tee $steps br_if $burn)"#;
const GROW: &str = "i32.const 1 memory.grow drop";
const SPIN: &str = "local.get 1 i32.const 4 i32.eq if (loop $spin br $spin) end";

#[derive(Clone, Copy)]
enum Abi {
    Core,
    Component,
}

enum Loaded {
    Core(VerifiedWasmPlugin),
    Component(VerifiedWasiComponent),
}

impl Abi {
    fn package(self, body: &str) -> VerifiedPluginPackage {
        let (source, protocol) = match self {
            Self::Core => (
                format!(
                    "(module {})",
                    ABI.replace(
                        "local.get 0 local.get 1",
                        &format!("{body} local.get 0 local.get 1")
                    )
                ),
                "codeagent.v1.wasm",
            ),
            Self::Component => (
                wasi::COMPONENT.replace(
                    "i32.const 0\n          call $read-environment",
                    &format!("{body}\n          i32.const 0\n          call $read-environment"),
                ),
                "codeagent.v1.worker",
            ),
        };
        signed_artifact(
            wat::parse_str(source).unwrap(),
            "wasm",
            protocol,
            "",
            131_072,
            u64::MAX,
            "",
        )
    }

    fn load(self, host: &WasmHost, package: &VerifiedPluginPackage) -> Loaded {
        match self {
            Self::Core => Loaded::Core(
                host.load_verified_package(package, &compatibility(), &capability())
                    .unwrap(),
            ),
            Self::Component => Loaded::Component(
                host.load_verified_component(
                    package,
                    &HostCompatibility::new("1.0.0", "test-platform", "codeagent.v1.worker")
                        .unwrap(),
                    &capability(),
                    WasiProfile::EmptyEnvironment,
                )
                .unwrap(),
            ),
        }
    }
}

impl Loaded {
    fn invoke(&self, input: &[u8]) -> Result<Vec<u8>, HostError> {
        match self {
            Self::Core(plugin) => plugin.invoke(input),
            Self::Component(plugin) => plugin.invoke(
                input,
                Instant::now() + Duration::from_secs(5),
                &CancellationToken::new(),
            ),
        }
    }

    fn exhausted_resource(&self) -> Option<ResourceKind> {
        match self {
            Self::Core(plugin) => plugin.exhausted_resource(),
            Self::Component(plugin) => plugin.exhausted_resource(),
        }
    }
}

#[test]
fn fuel_memory_and_local_deadline_seal_each_exact_package_for_both_abis() {
    for abi in [Abi::Core, Abi::Component] {
        for (resource, body, normal_input, limits) in [
            (
                ResourceKind::Fuel,
                BURN,
                b"long".as_slice(),
                WasmLimits {
                    fuel: 200,
                    ..WasmLimits::default()
                },
            ),
            (
                ResourceKind::Memory,
                GROW,
                b"long".as_slice(),
                WasmLimits {
                    max_memory_bytes: 65_536,
                    ..WasmLimits::default()
                },
            ),
            (
                ResourceKind::Deadline,
                SPIN,
                b"x".as_slice(),
                WasmLimits {
                    invocation_timeout: Duration::from_millis(40),
                    fuel: u64::MAX,
                    ..WasmLimits::default()
                },
            ),
        ] {
            let package = abi.package(body);
            let host = WasmHost::new(limits).unwrap();
            let first = abi.load(&host, &package);
            assert_eq!(first.exhausted_resource(), None);
            assert_eq!(
                first.invoke(b"long"),
                Err(HostError::ResourceExhausted(resource))
            );
            assert_eq!(first.exhausted_resource(), Some(resource));
            drop(first);
            let new_handle = abi.load(&host, &package);
            assert_eq!(new_handle.exhausted_resource(), Some(resource));
            assert_eq!(
                new_handle.invoke(normal_input),
                Err(HostError::Unhealthy),
                "{resource:?}"
            );

            // 用完全相同的签名包验证合理额度可执行正常请求，排除来宾 ABI 缺陷。
            let normal_host = WasmHost::new(WasmLimits::default()).unwrap();
            let healthy = abi.load(&normal_host, &package);
            assert_eq!(healthy.invoke(normal_input).unwrap(), normal_input);
            assert_eq!(healthy.exhausted_resource(), None);
        }
    }
}

#[test]
fn earlier_caller_deadline_and_explicit_cancellation_leave_the_component_usable() {
    let abi = Abi::Component;
    let package = abi.package(SPIN);
    let host = WasmHost::new(WasmLimits {
        fuel: u64::MAX,
        ..WasmLimits::default()
    })
    .unwrap();
    let Loaded::Component(plugin) = abi.load(&host, &package) else {
        unreachable!()
    };
    let live = CancellationToken::new();
    assert_eq!(
        plugin.invoke(b"long", Instant::now() + Duration::from_millis(40), &live),
        Err(HostError::ResourceExhausted(ResourceKind::Deadline))
    );
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert_eq!(
        plugin.invoke(b"long", Instant::now() + Duration::from_secs(2), &cancelled),
        Err(HostError::Cancelled)
    );
    let in_flight = CancellationToken::new();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(25));
            in_flight.cancel();
        });
        assert_eq!(
            plugin.invoke(b"long", Instant::now() + Duration::from_secs(2), &in_flight),
            Err(HostError::Cancelled)
        );
    });
    let oversized = vec![0; 1024 * 1024 + 1];
    assert_eq!(
        plugin.invoke(&oversized, Instant::now() + Duration::from_secs(2), &live),
        Err(HostError::ResourceExhausted(ResourceKind::MessageBytes))
    );
    let new_handle = abi.load(&host, &package);
    assert_eq!(new_handle.invoke(b"x").unwrap(), b"x");
    assert_eq!(new_handle.exhausted_resource(), None);
}

#[test]
fn package_cancellation_interrupts_running_component_without_cancelling_turn() {
    let abi = Abi::Component;
    let package = abi.package(SPIN);
    let host = WasmHost::new(WasmLimits {
        invocation_timeout: Duration::from_secs(2),
        fuel: u64::MAX,
        max_concurrent_invocations: 1,
        ..WasmLimits::default()
    })
    .unwrap();
    let Loaded::Component(plugin) = abi.load(&host, &package) else {
        unreachable!()
    };
    let turn = CancellationToken::new();
    let revoked = CancellationToken::new();
    std::thread::scope(|scope| {
        let execution = scope.spawn(|| {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let result =
                    plugin.invoke_with_package_cancellation(b"long", deadline, &turn, &revoked);
                if result != Err(HostError::ResourceExhausted(ResourceKind::Concurrency)) {
                    return result;
                }
                std::thread::yield_now();
            }
        });
        let until = Instant::now() + Duration::from_secs(1);
        loop {
            match plugin.invoke(b"x", until, &turn) {
                Err(HostError::ResourceExhausted(ResourceKind::Concurrency)) => break,
                Ok(_) if Instant::now() < until => std::thread::sleep(Duration::from_millis(1)),
                result => panic!("running invocation did not reserve the only store: {result:?}"),
            }
        }
        revoked.cancel();
        assert_eq!(execution.join().unwrap(), Err(HostError::Cancelled));
    });
    assert!(!turn.is_cancelled());
    assert_eq!(plugin.exhausted_resource(), None);
    assert_eq!(
        plugin
            .invoke(b"x", Instant::now() + Duration::from_secs(2), &turn)
            .unwrap(),
        b"x"
    );
}

#[test]
fn a_probe_only_attributes_its_deadline_after_wasmtime_enters_the_guest() {
    use codeagent_plugin_sandbox_isolation::wasm_host::WasiProbeExecution;

    let package = Abi::Component.package(SPIN);
    let host = WasmHost::new(WasmLimits {
        invocation_timeout: Duration::from_secs(2),
        fuel: u64::MAX,
        ..WasmLimits::default()
    })
    .unwrap();
    let Loaded::Component(plugin) = Abi::Component.load(&host, &package) else {
        unreachable!()
    };
    let cancel = CancellationToken::new();
    let revoked = CancellationToken::new();
    let deferred = WasiProbeExecution::default();
    assert!(!deferred.expire());
    assert_eq!(
        plugin.invoke_probe(
            b"long",
            Instant::now() + Duration::from_secs(1),
            &cancel,
            &revoked,
            &deferred
        ),
        Err(HostError::Cancelled)
    );
    assert!(!deferred.expire());

    let running = WasiProbeExecution::default();
    assert_eq!(
        plugin.invoke_probe(
            b"long",
            Instant::now() + Duration::from_millis(50),
            &cancel,
            &revoked,
            &running
        ),
        Err(HostError::ResourceExhausted(ResourceKind::Deadline))
    );
    assert!(running.expire());
    assert_eq!(plugin.exhausted_resource(), None);
    let completed = WasiProbeExecution::default();
    assert_eq!(
        plugin
            .invoke_probe(
                b"x",
                Instant::now() + Duration::from_secs(1),
                &cancel,
                &revoked,
                &completed
            )
            .unwrap(),
        b"x"
    );
    assert!(!completed.expire());
}
