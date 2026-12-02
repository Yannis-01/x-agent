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
fn prospective_path_does_not_traverse_through_a_regular_file() {
    let work = tempfile::tempdir().unwrap();
    let file = work.path().join("config.json");
    fs::write(&file, "not a directory").unwrap();
    let path = file.join("..").join("agent-data");
    assert_eq!(
        prospective_path(&path).unwrap_err().kind(),
        io::ErrorKind::NotADirectory
    );
}

#[test]
fn registration_adoption_distinguishes_disabled_units_from_query_failures() {
    let temporary = tempfile::tempdir().unwrap();
    let file = temporary.path().join("codeagent-test.service");
    let definition = format!("# {}\n[Unit]", ownership::marker("test"));
    fs::write(&file, &definition).unwrap();
    let backend = Manager::Systemd {
        file,
        unit: "codeagent-test.service".into(),
    };
    let expected = receipt::digest(definition.as_bytes());
    let disabled = |_: &Path, args: &[&OsStr]| {
        Ok(args
            .contains(&OsStr::new("--property=UnitFileState"))
            .then(|| b"disabled\n".to_vec()))
    };
    assert!(!backend.registration_adopted(&expected, &disabled).unwrap());
    // 平台定义属于另一次安装时，本次请求确定未被接管，调用方据此撤回新收据。
    assert!(
        !backend
            .registration_adopted(&"0".repeat(64), &disabled)
            .unwrap()
    );
    let unavailable = |_: &Path, _: &[&OsStr]| Ok(None);
    assert!(
        backend
            .registration_adopted(&expected, &unavailable)
            .is_err()
    );
}

#[test]
fn registration_adoption_rolls_back_when_windows_task_is_absent() {
    let backend = Manager::Windows {
        program: PathBuf::from("schtasks.exe"),
        task: "CodeAgent-test".into(),
        sid: "S-1-5-21-123-456-789-1000".into(),
    };
    let xml_query: [&OsStr; 4] = [
        "/Query".as_ref(),
        "/TN".as_ref(),
        "CodeAgent-test".as_ref(),
        "/XML".as_ref(),
    ];
    let absent = |_: &Path, args: &[&OsStr]| {
        Ok(if args == xml_query {
            None
        } else {
            Some(b"\"\\CodeAgent-other\",\"N/A\",\"Ready\"\r\n".to_vec())
        })
    };
    assert!(
        !backend
            .registration_adopted(&"a".repeat(64), &absent)
            .unwrap()
    );
    // 任务清单本身不可用时，任务是否存在仍不确定，不能当成未注册。
    let uncertain = |_: &Path, _: &[&OsStr]| Ok(None);
    assert!(
        backend
            .registration_adopted(&"a".repeat(64), &uncertain)
            .is_err()
    );
}
use std::cell::{Cell, RefCell};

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

fn no_registration(_: &Path, _: &[&OsStr]) -> io::Result<Option<Vec<u8>>> {
    Ok(None)
}

#[test]
fn unmanaged_unix_definition_is_never_started_stopped_or_removed() {
    let directory = tempfile::tempdir().unwrap();
    let systemd = directory.path().join("codeagent-unowned.service");
    let macos = directory.path().join("local.codeagent.unowned.plist");
    for (backend, file) in [
        (
            Manager::Systemd {
                file: systemd.clone(),
                unit: "codeagent-unowned.service".into(),
            },
            systemd,
        ),
        (
            Manager::Macos {
                file: macos.clone(),
                service: "gui/501/local.codeagent.unowned".into(),
                domain: "gui/501".into(),
            },
            macos,
        ),
    ] {
        std::fs::write(&file, "external definition").unwrap();
        let calls = Cell::new(0);
        let run = |_: &Path, _: &[&OsStr]| {
            calls.set(calls.get() + 1);
            Ok(true)
        };
        for action in [
            Action::Start,
            Action::Status,
            Action::Stop,
            Action::Uninstall,
        ] {
            assert!(backend.apply(action, None, &run, &no_registration).is_err());
            assert_eq!(calls.get(), 0);
            assert_eq!(
                std::fs::read_to_string(&file).unwrap(),
                "external definition"
            );
        }
    }
}

#[test]
fn startup_identity_is_bound_to_the_data_directory() {
    let first = identity("C:\\CodeAgent One");
    let second = identity("C:\\CodeAgent Two");
    assert_eq!(first.len(), 32);
    assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_ne!(first, second);
}

#[test]
fn installed_unit_receipt_rejects_an_edited_executable_with_an_intact_marker() {
    let temporary = tempfile::tempdir().unwrap();
    let file = temporary.path().join("codeagent-test.service");
    let original = format!(
        "# {}\n[Service]\nExecStart=/usr/bin/codeagent-server\n",
        ownership::marker("test")
    );
    let manager = Manager::Systemd {
        file: file.clone(),
        unit: "codeagent-test.service".into(),
    };
    let receipt = manager.definition_digest(&original).unwrap();
    std::fs::write(&file, &original).unwrap();
    manager
        .verify_execution(&receipt, &no_registration)
        .unwrap();
    std::fs::write(&file, original.replace("codeagent-server", "other-program")).unwrap();
    assert!(
        manager
            .verify_execution(&receipt, &no_registration)
            .is_err()
    );
}

#[test]
fn systemd_drop_in_cannot_override_the_expected_executable() {
    let temporary = tempfile::tempdir().unwrap();
    let file = temporary.path().join("codeagent-test.service");
    let definition = format!(
        "# {}\n[Service]\nExecStart=/usr/bin/codeagent-server\n",
        ownership::marker("test")
    );
    let query = |_: &Path, args: &[&OsStr]| match args[2].to_str() {
        Some("--property=FragmentPath") => Ok(Some(format!("{}\n", file.display()).into_bytes())),
        Some("--property=DropInPaths") => Ok(Some(b"/user/override.conf\n".to_vec())),
        Some("--property=NeedDaemonReload") => Ok(Some(b"no\n".to_vec())),
        _ => panic!("unexpected systemd query"),
    };
    let manager = Manager::Systemd {
        file: file.clone(),
        unit: "codeagent-test.service".into(),
    };
    std::fs::write(&file, &definition).unwrap();
    let run = |_: &Path, _: &[&OsStr]| -> io::Result<bool> {
        panic!("override must fail before native action")
    };
    assert!(manager.apply(Action::Start, None, &run, &query).is_err());
    assert!(
        manager
            .apply(Action::Uninstall, None, &run, &query)
            .is_err()
    );
}

#[test]
fn failed_systemd_reload_leaves_verified_definition_for_a_safe_uninstall_retry() {
    let temporary = tempfile::tempdir().unwrap();
    let file = temporary.path().join("registered.service");
    let definition = format!(
        "# {}\n[Service]\nExecStart=/known/program\n",
        ownership::marker("test")
    );
    std::fs::write(&file, &definition).unwrap();
    let backend = Manager::Systemd {
        file: file.clone(),
        unit: "codeagent-test.service".into(),
    };
    let expected = backend.definition_digest(&definition).unwrap();
    let failed = |_: &Path, args: &[&OsStr]| Ok(args[1] != "daemon-reload");
    assert!(
        backend
            .apply(Action::Uninstall, None, &failed, &no_registration)
            .is_err()
    );
    backend
        .verify_execution(&expected, &no_registration)
        .unwrap();
    let reloads = Cell::new(0);
    let succeeded = |_: &Path, args: &[&OsStr]| {
        if args[1] == "daemon-reload" {
            reloads.set(reloads.get() + 1);
        } else {
            assert_eq!(reloads.get(), 1);
        }
        Ok(true)
    };
    let query = |_: &Path, args: &[&OsStr]| match args[2].to_str() {
        Some("--property=FragmentPath") if !file.is_file() => Ok(Some(b"\n".to_vec())),
        Some("--property=FragmentPath") => Ok(Some(format!("{}\n", file.display()).into_bytes())),
        Some("--property=DropInPaths") => Ok(Some(b"\n".to_vec())),
        Some("--property=NeedDaemonReload") => Ok(Some(if reloads.get() == 0 {
            b"yes".to_vec()
        } else {
            b"no".to_vec()
        })),
        _ => panic!("unexpected systemd query"),
    };
    backend
        .apply(Action::Uninstall, None, &succeeded, &query)
        .unwrap();
    assert_eq!(reloads.get(), 2);
    assert!(!file.exists());
}

#[test]
fn task_receipt_detects_execution_changes_but_accepts_export_normalization() {
    let sid = "S-1-5-21-1-2-3-4";
    let marker = ownership::marker("test");
    let definition = format!(
        r#"<Task><RegistrationInfo><URI>\CodeAgent-test</URI><Description>{marker}</Description></RegistrationInfo><Principals><Principal id="CodeAgentLocalUser"><UserId>{sid}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals><Actions Context="CodeAgentLocalUser"><Exec><Command>C:\Program Files\CodeAgent &amp; Tools\server.exe</Command><Arguments>--data-dir &quot;C:\Code Agent Data&quot;</Arguments></Exec></Actions></Task>"#
    );
    let manager = Manager::Windows {
        program: PathBuf::from("schtasks.exe"),
        task: "CodeAgent-test".into(),
        sid: sid.into(),
    };
    let receipt = manager.definition_digest(&definition).unwrap();
    let normalized = definition
        .replace("&quot;", "\"")
        .replace("</Exec>", "<WorkingDirectory />\r\n</Exec>");
    manager
        .verify_execution(&receipt, &|_: &Path, _: &[&OsStr]| {
            Ok(Some(normalized.as_bytes().to_vec()))
        })
        .unwrap();
    for altered in [
        definition.replace("server.exe", "other.exe"),
        definition.replace("Code Agent Data", "Different Directory"),
        definition.replace("LeastPrivilege", "HighestAvailable"),
        definition.replace("</Exec>", "</Exec><ComHandler/>"),
    ] {
        assert!(
            manager
                .verify_execution(&receipt, &|_: &Path, _: &[&OsStr]| Ok(Some(
                    altered.as_bytes().to_vec()
                )))
                .is_err()
        );
    }
}

#[test]
fn unix_registration_never_replaces_a_different_definition() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("unit.conf");
    assert!(install_definition(&path, "first").unwrap());
    assert!(!install_definition(&path, "first").unwrap());
    let error = install_definition(&path, "different").unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read_to_string(path).unwrap(), "first");
}

#[test]
fn instance_status_distinguishes_liveness_from_the_last_recorded_state() {
    let directory = tempfile::tempdir().unwrap();
    assert!(!instance_lock_held(directory.path()).unwrap());
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(directory.path().join("service.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    assert!(instance_lock_held(directory.path()).unwrap());
    drop(lock);
    assert!(!instance_lock_held(directory.path()).unwrap());
}

#[test]
fn systemd_install_reload_enable_and_stop_uninstall_are_ordered() {
    let directory = tempfile::tempdir().unwrap();
    let backend = Manager::Systemd {
        file: directory.path().join("codeagent-test.service"),
        unit: "codeagent-test.service".into(),
    };
    let definition = format!("# {}\n[Unit]", ownership::marker("test"));
    let calls = RefCell::new(Vec::new());
    let run = |program: &Path, args: &[&OsStr]| {
        calls.borrow_mut().push((
            program.to_owned(),
            args.iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
        ));
        Ok(true)
    };
    backend
        .apply(Action::Install, Some(&definition), &run, &no_registration)
        .unwrap();
    backend
        .apply(Action::Start, None, &run, &no_registration)
        .unwrap();
    backend
        .apply(Action::Status, None, &run, &no_registration)
        .unwrap();
    backend
        .apply(Action::Stop, None, &run, &no_registration)
        .unwrap();
    backend
        .apply(Action::Uninstall, None, &run, &no_registration)
        .unwrap();
    let calls = calls.into_inner();
    assert_eq!(
        calls
            .iter()
            .map(|call| call.1[1].as_str())
            .collect::<Vec<_>>(),
        [
            "daemon-reload",
            "enable",
            "start",
            "show",
            "stop",
            "disable",
            "daemon-reload"
        ]
    );
    assert!(
        calls.iter().all(
            |(program, args)| program == Path::new("/usr/bin/systemctl") && args[0] == "--user"
        )
    );
    let Manager::Systemd { file, .. } = backend else {
        unreachable!()
    };
    assert!(!file.exists());
}

#[test]
fn macos_uses_the_current_gui_domain_and_never_kickstarts_with_force() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("fixture.plist");
    let backend = Manager::Macos {
        file: path.clone(),
        service: "gui/501/local.codeagent.fixture".into(),
        domain: "gui/501".into(),
    };
    let calls = RefCell::new(Vec::new());
    let running = Cell::new(false);
    let definition = format!("<!-- {} -->\n<plist/>", ownership::marker("fixture"));
    let run = |program: &Path, args: &[&OsStr]| {
        assert_eq!(program, Path::new("/bin/launchctl"));
        calls.borrow_mut().push(
            args.iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
        );
        match args[0].to_str() {
            Some("bootstrap") => running.set(true),
            Some("bootout") => running.set(false),
            _ => {}
        }
        Ok(true)
    };
    let query = |program: &Path, args: &[&OsStr]| {
        assert_eq!(program, Path::new("/bin/launchctl"));
        assert_eq!(args, ["print", "gui/501/local.codeagent.fixture"]);
        calls.borrow_mut().push(
            args.iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect(),
        );
        Ok(running
            .get()
            .then(|| format!("job = {{\n    path = {}\n}}\n", path.display()).into_bytes()))
    };
    backend
        .apply(Action::Install, Some(&definition), &run, &query)
        .unwrap();
    backend.apply(Action::Start, None, &run, &query).unwrap();
    backend.apply(Action::Stop, None, &run, &query).unwrap();
    backend
        .apply(Action::Uninstall, None, &run, &query)
        .unwrap();
    let calls = calls.into_inner();
    assert_eq!(calls[1][0..2], ["bootstrap", "gui/501"]);
    assert_eq!(calls[3], ["kickstart", "gui/501/local.codeagent.fixture"]);
    assert_eq!(calls[5], ["bootout", "gui/501/local.codeagent.fixture"]);
    let Manager::Macos { file, .. } = backend else {
        unreachable!()
    };
    assert!(!file.exists());
}

#[test]
fn windows_registration_does_not_use_force_or_password_arguments() {
    let executable = PathBuf::from("C:\\Windows\\System32\\schtasks.exe");
    let backend = Manager::Windows {
        program: executable.clone(),
        task: "CodeAgent-test".into(),
        sid: "S-1-5-21-123-456-789-1000".into(),
    };
    let run = |program: &Path, args: &[&OsStr]| {
        assert_eq!(program, executable);
        assert_eq!(
            args[..5],
            [
                "/Create",
                "/TN",
                "CodeAgent-test",
                "/XML",
                args[4].to_str().unwrap()
            ]
        );
        assert_eq!(args.len(), 5);
        let body = std::fs::read(Path::new(args[4])).unwrap();
        assert_eq!(&body[..2], &[0xff, 0xfe]);
        let (words, remainder) = body[2..].as_chunks::<2>();
        assert!(remainder.is_empty());
        let body: Vec<_> = words.iter().copied().map(u16::from_le_bytes).collect();
        assert_eq!(String::from_utf16(&body).unwrap(), "<Task/>");
        Ok(true)
    };
    backend
        .apply(Action::Install, Some("<Task/>"), &run, &no_registration)
        .unwrap();
    backend
        .disarm(&|program, args| {
            assert_eq!(program, executable);
            assert_eq!(args, ["/Change", "/TN", "CodeAgent-test", "/Disable"]);
            Ok(true)
        })
        .unwrap();
}

#[test]
fn windows_lifecycle_compares_task_registration_and_user_before_native_mutation() {
    let sid = "S-1-5-21-123-456-789-1000";
    let backend = Manager::Windows {
        program: PathBuf::from("schtasks.exe"),
        task: "CodeAgent-test".into(),
        sid: sid.into(),
    };
    let marker = ownership::marker("test");
    let definition = format!(
        r#"<Task><RegistrationInfo><URI>\CodeAgent-test</URI><Description>{marker}</Description></RegistrationInfo><Principals><Principal id="Owner"><UserId>{sid}</UserId></Principal></Principals></Task>"#
    );
    let calls = Cell::new(0);
    let run = |_: &Path, _: &[&OsStr]| {
        calls.set(calls.get() + 1);
        Ok(true)
    };
    for rejected in [
        definition.replace(&marker, "someone else's service"),
        definition.replace("CodeAgent-test", "CodeAgent-other"),
        definition.replace(sid, "S-1-5-18"),
        format!("<!-- {definition} -->"),
    ] {
        let query = |_: &Path, args: &[&OsStr]| {
            assert_eq!(args, ["/Query", "/TN", "CodeAgent-test", "/XML"]);
            Ok(Some(rejected.as_bytes().to_vec()))
        };
        assert!(backend.apply(Action::Start, None, &run, &query).is_err());
        assert!(backend.apply(Action::Status, None, &run, &query).is_err());
        assert!(
            backend
                .apply(Action::Install, Some(&definition), &run, &query)
                .is_err()
        );
        assert!(
            backend
                .apply(Action::Uninstall, None, &run, &query)
                .is_err()
        );
        assert!(backend.require_windows_task(&query).is_err());
        assert_eq!(calls.get(), 0);
    }
    let query = |_: &Path, _: &[&OsStr]| {
        let mut utf16 = vec![0xff, 0xfe];
        utf16.extend(definition.encode_utf16().flat_map(u16::to_le_bytes));
        Ok(Some(utf16))
    };
    backend.apply(Action::Status, None, &run, &query).unwrap();
    assert_eq!(calls.get(), 0);
    backend.apply(Action::Start, None, &run, &query).unwrap();
    assert_eq!(calls.get(), 1);
}

#[test]
fn an_unix_manager_loaded_from_another_definition_is_never_acted_on() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("managed.service");
    let foreign = directory.path().join("other.service");
    let definition = format!("# {}\n[Unit]", ownership::marker("test"));
    std::fs::write(&file, &definition).unwrap();
    std::fs::write(&foreign, "[Unit]").unwrap();
    let backend = Manager::Systemd {
        file: file.clone(),
        unit: "codeagent-test.service".into(),
    };
    let no_mutation = |_: &Path, _: &[&OsStr]| -> io::Result<bool> {
        panic!("native command cannot act on a loaded unit from a different file");
    };
    let query = |_: &Path, args: &[&OsStr]| {
        assert_eq!(
            args,
            [
                "--user",
                "show",
                "--property=FragmentPath",
                "--value",
                "codeagent-test.service"
            ]
        );
        Ok(Some(format!("{}\n", foreign.display()).into_bytes()))
    };
    for action in [
        Action::Install,
        Action::Start,
        Action::Stop,
        Action::Uninstall,
    ] {
        assert!(
            backend
                .apply(action, Some(&definition), &no_mutation, &query)
                .is_err()
        );
    }
    assert_eq!(std::fs::read_to_string(file).unwrap(), definition);
    assert_eq!(std::fs::read_to_string(foreign).unwrap(), "[Unit]");
}

#[path = "tests/uninstall.rs"]
mod uninstall;
