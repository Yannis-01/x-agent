//! Worker Provider 启动选择和原有模型、工具开关互斥。

use super::*;

#[test]
fn worker_provider_keeps_a_single_read_only_model_route() {
    let pin = format!("example.model@1.0.0#{}", "a".repeat(64));
    let parse = |extra: &[&str]| {
        options(
            ["--data-dir", "test", "--worker-provider", &pin]
                .into_iter()
                .chain(extra.iter().copied())
                .map(OsString::from),
        )
    };
    let options = parse(&[]).unwrap().unwrap();
    assert!(options.worker.unwrap().is_provider());
    assert!(options.model_provider.is_none());
    assert!(parse(&["--model-address", "127.0.0.1:9000", "--model", "other"]).is_err());
    assert!(parse(&["--wasm-text-tool", "uppercase=example.tool@1.0.0"]).is_err());
    assert!(parse(&["--wasm-memory", "example.memory@1.0.0"]).is_err());
    assert!(parse(&["--worker", &pin]).is_err());
}

#[test]
fn stateful_control_option_accepts_one_exact_worker_pin() {
    let pin = format!("example.control@1.0.0#{}", "a".repeat(64));
    let parse = |extra: &[&str]| {
        options(
            ["--data-dir", "test", "--worker-stateful", &pin]
                .into_iter()
                .chain(extra.iter().copied())
                .map(OsString::from),
        )
    };
    let worker = parse(&[]).unwrap().unwrap().worker.unwrap();
    assert_eq!(worker.plugin_id(), "example.control");
    assert!(parse(&["--worker", &pin]).is_err());
    assert!(parse(&["--worker-provider", &pin]).is_err());
}
