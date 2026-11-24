//! 启动配置只能为同一只读操作选择一个插件实现。

use super::*;

#[test]
fn streaming_selection_requires_the_loopback_provider() {
    let parse = |flags: &[&str]| {
        options(
            ["--data-dir", "test"]
                .into_iter()
                .chain(flags.iter().copied())
                .map(OsString::from),
        )
    };
    assert!(!parse(&[]).unwrap().unwrap().model_streaming);
    assert!(parse(&["--model-streaming", "true"]).is_err());
    assert!(
        parse(&[
            "--model-address",
            "127.0.0.1:9000",
            "--model",
            "example",
            "--model-streaming",
            "true",
        ])
        .unwrap()
        .unwrap()
        .model_streaming
    );
}

#[test]
fn allows_two_distinct_wasi_routes_and_rejects_an_ambiguous_route() {
    let parse = |second| {
        options(
            [
                "--data-dir",
                "test",
                "--wasm-text-tool",
                "uppercase=example.upper@1.0.0",
                "--wasm-text-tool",
                second,
            ]
            .map(OsString::from)
            .into_iter(),
        )
    };
    assert!(parse("count_characters=example.count@1.0.0").is_ok());
    assert!(parse("uppercase=example.alias@1.0.0").is_err());
}

#[test]
fn wasi_memory_requires_one_binding_and_its_own_loopback_configuration() {
    let parse = |args: &[&str]| {
        options(
            ["--data-dir", "test", "--wasm-memory", "example.rank@1.0.0"]
                .into_iter()
                .chain(args.iter().copied())
                .map(OsString::from),
        )
    };
    assert!(parse(&[]).is_err());
    let model = ["--model-address", "127.0.0.1:9000", "--model", "example"];
    assert!(parse(&model).is_ok());
    for extra in [
        ["--wasm-memory", "example.second@1.0.0"],
        ["--wasm-text-tool", "uppercase=example.rank@1.0.0"],
    ] {
        let mut args = model.to_vec();
        args.extend(extra);
        assert!(parse(&args).is_err());
    }
}
