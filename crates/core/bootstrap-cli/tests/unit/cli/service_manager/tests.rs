use super::*;

#[test]
fn managed_service_rejects_overlapping_data_without_creating_a_directory() {
    let work = tempfile::tempdir().unwrap();
    let release = work.path().join("release");
    fs::create_dir(&release).unwrap();
    for name in ["versions", "updates"] {
        fs::create_dir(release.join(name)).unwrap();
    }
    fs::write(release.join("release-public-key.hex"), "a".repeat(64)).unwrap();
    let check = |base: &Path| {
        let data = base.join("new-service-data");
        let arguments = [
            "--release-root".into(),
            release.clone().into_os_string(),
            "--data-dir".into(),
            data.clone().into_os_string(),
        ];
        assert_eq!(
            run(Action::Install, arguments.into_iter())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(!data.exists());
    };
    check(&release);
    #[cfg(unix)]
    {
        let link = work.path().join("release-alias");
        std::os::unix::fs::symlink(&release, &link).unwrap();
        check(&link);
    }
}

#[test]
fn managed_options_validate_profile_and_preserve_explicit_model_and_plugin_pins() {
    use super::deployment::DeploymentArguments;
    let temporary = tempfile::tempdir().unwrap();
    let profile = temporary.path().join("CodeAgent Profile.yaml");
    std::fs::write(&profile, "transport:\n  bind: [127.0.0.1]\n").unwrap();
    let data = normalized_path(temporary.path()).unwrap();
    let mut arguments = DeploymentArguments::default();
    let worker = format!("sample.worker@1.0.0#{}", "a".repeat(64));
    for (flag, value) in [
        ("--profile", profile.into_os_string()),
        ("--model-address", "127.0.0.1:8888".into()),
        ("--model", "test model name".into()),
        ("--worker", worker.clone().into()),
        ("--wasm-text-tool", "uppercase=sample.wasm@1.0.0".into()),
        (
            "--wasm-text-tool",
            "count_characters=sample.counter@1.0.0".into(),
        ),
    ] {
        assert!(DeploymentArguments::accepts(flag));
        arguments.push(flag, value).unwrap();
    }
    let (values, transport) = arguments
        .validate(&data, "127.0.0.1:8765".parse().unwrap())
        .unwrap();
    assert!(values[1].ends_with("CodeAgent Profile.yaml"));
    assert_eq!(
        &values[4..],
        &[
            "--model",
            "test model name",
            "--worker",
            worker.as_str(),
            "--wasm-text-tool",
            "uppercase=sample.wasm@1.0.0",
            "--wasm-text-tool",
            "count_characters=sample.counter@1.0.0"
        ]
    );
    assert_eq!(
        transport.bind,
        ["127.0.0.1".parse::<std::net::IpAddr>().unwrap()]
    );
    assert!(!DeploymentArguments::accepts("--model-token"));
}

#[test]
fn managed_model_constraints_reject_invalid_addresses_and_injected_line_breaks() {
    use super::deployment::DeploymentArguments;
    for (address, model) in [
        ("192.0.2.20:8080", "legitimate"),
        ("127.0.0.1:8080", "model\n[Install]"),
    ] {
        let mut arguments = DeploymentArguments::default();
        arguments.push("--model-address", address.into()).unwrap();
        arguments.push("--model", model.into()).unwrap();
        assert!(
            arguments
                .validate("data", "127.0.0.1:8765".parse().unwrap())
                .is_err()
        );
    }
}

#[test]
fn managed_install_rejects_overlapping_worker_and_wasi_text_routes() {
    use super::deployment::DeploymentArguments;
    let mut arguments = DeploymentArguments::default();
    arguments
        .push("--model-address", "127.0.0.1:8080".into())
        .unwrap();
    arguments.push("--model", "model".into()).unwrap();
    arguments
        .push("--wasm-text-tool", "uppercase=wasi.demo@1.0.0".into())
        .unwrap();
    arguments
        .push(
            "--worker-text-tool",
            format!("uppercase=worker.demo@1.0.0#{}", "a".repeat(64)).into(),
        )
        .unwrap();
    let result = arguments.validate("data", "127.0.0.1:8765".parse().unwrap());
    assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::InvalidInput));
}

#[test]
fn managed_profile_accepts_artifact_approval_with_a_configured_model() {
    use super::deployment::DeploymentArguments;
    let temporary = tempfile::tempdir().unwrap();
    let profile = temporary.path().join("profile.yaml");
    std::fs::write(&profile, "runtime:\n  artifact_tool_enabled: true\n").unwrap();
    let mut arguments = DeploymentArguments::default();
    arguments
        .push("--profile", profile.into_os_string())
        .unwrap();
    arguments
        .push("--model-address", "127.0.0.1:12345".into())
        .unwrap();
    arguments.push("--model", "local".into()).unwrap();
    let result = arguments.validate("data", "127.0.0.1:8765".parse().unwrap());
    assert!(result.is_ok());
}

#[test]
fn managed_worker_executor_requires_artifact_profile_and_preserves_the_exact_pin() {
    use super::deployment::DeploymentArguments;

    let temporary = tempfile::tempdir().unwrap();
    let profile = temporary.path().join("profile.yaml");
    std::fs::write(&profile, "runtime:\n  artifact_tool_enabled: true\n").unwrap();
    let pin = format!("sample.executor@2.0.0#{}", "c".repeat(64));
    let bind = "127.0.0.1:8765".parse().unwrap();
    let mut arguments = DeploymentArguments::default();
    arguments
        .push("--worker-executor", pin.clone().into())
        .unwrap();
    assert!(arguments.validate("data", bind).is_err());
    assert!(DeploymentArguments::accepts("--worker-executor"));

    for conflict in [false, true] {
        let mut arguments = DeploymentArguments::default();
        arguments
            .push("--profile", profile.as_os_str().into())
            .unwrap();
        arguments
            .push("--model-address", "127.0.0.1:12345".into())
            .unwrap();
        arguments.push("--model", "local".into()).unwrap();
        arguments
            .push("--worker-executor", pin.clone().into())
            .unwrap();
        if conflict {
            arguments.push("--worker", pin.clone().into()).unwrap();
            assert!(arguments.validate("data", bind).is_err());
        } else {
            let (values, _) = arguments.validate("data", bind).unwrap();
            assert_eq!(&values[6..], ["--worker-executor", &pin]);
        }
    }
}

#[test]
fn managed_worker_memory_requires_a_retrieval_profile_and_preserves_the_exact_pin() {
    use super::deployment::DeploymentArguments;

    let temporary = tempfile::tempdir().unwrap();
    let profile = temporary.path().join("Memory Profile.yaml");
    let pin = format!("sample.rank@1.2.3#{}", "d".repeat(64));
    let bind = "127.0.0.1:8765".parse().unwrap();
    assert!(DeploymentArguments::accepts("--worker-memory"));
    for enable in [false, true] {
        std::fs::write(
            &profile,
            format!("runtime:\n  memory_retrieval_enabled: {enable}\n"),
        )
        .unwrap();
        let mut arguments = DeploymentArguments::default();
        for (flag, value) in [
            ("--profile", profile.as_os_str().into()),
            ("--model-address", "[::1]:8080".into()),
            ("--model", "fixture".into()),
            ("--worker-memory", pin.clone().into()),
            ("--wasm-text-tool", "uppercase=sample.upper@1.0.0".into()),
        ] {
            arguments.push(flag, value).unwrap();
        }
        let result = arguments.validate("data", bind);
        if enable {
            let (values, _) = result.unwrap();
            assert_eq!(
                &values[6..],
                [
                    "--worker-memory",
                    &pin,
                    "--wasm-text-tool",
                    "uppercase=sample.upper@1.0.0"
                ]
            );
        } else {
            assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::InvalidInput));
        }
    }
}
