//! Worker Memory 的原生启动选项与其它运行路由共用校验。

use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use super::*;

#[test]
fn worker_memory_requires_an_exact_pin_and_a_loopback_model() {
    let parse = |flags: &[&str]| {
        options(
            ["--data-dir", "test"]
                .into_iter()
                .chain(flags.iter().copied())
                .map(OsString::from),
        )
    };
    let pin = format!("sample.rank@1.0.0#{}", "a".repeat(64));
    let mut model = ["--model-address", "127.0.0.1:9000", "--model", "fixture"];
    let worker = ["--worker-memory", pin.as_str()];
    assert!(parse(&worker).is_err());
    assert!(parse(&[&model[..], &["--worker-memory", "sample.rank@1.0.0"]].concat()).is_err());
    let valid = [&model[..], &worker].concat();
    let config = parse(&valid).unwrap().unwrap();
    let binding = config.worker.as_ref().unwrap();
    assert_eq!(binding.plugin_id(), "sample.rank");
    assert!(binding.is_memory());
    assert!(binding.operation().is_none());
    assert!(
        parse(
            &[
                &valid[..],
                &["--wasm-text-tool", "uppercase=sample.upper@1.0.0"]
            ]
            .concat()
        )
        .is_ok()
    );
    for flags in [
        worker,
        ["--worker", pin.as_str()],
        ["--wasm-memory", "sample.other@1.0.0"],
        ["--wasm-text-tool", "uppercase=sample.rank@1.0.0"],
    ] {
        assert!(parse(&[&valid[..], &flags].concat()).is_err());
    }
    for address in ["192.0.2.6:9000", "127.0.0.1:0"] {
        model[1] = address;
        assert!(parse(&[&model[..], &worker].concat()).is_err());
    }
}

#[test]
fn native_worker_memory_requires_enabled_retrieval_in_the_profile() {
    let pin = format!("sample.rank@1.0.0#{}", "a".repeat(64));
    let worker = WorkerBinding::parse_memory(&pin).unwrap();
    assert!(matches!(
        validate_memory_profile(&Profile::default(), None, Some(&worker)),
        Err(error) if error.kind() == io::ErrorKind::InvalidInput
    ));
    let profile =
        Profile::from_yaml("memory", "runtime:\n  memory_retrieval_enabled: true\n").unwrap();
    validate_memory_profile(&profile, None, Some(&worker)).unwrap();
}
