use super::*;

#[test]
fn windows_uninstall_retries_a_deleted_task_after_the_confirmation_query_fails() {
    let directory = tempfile::tempdir().unwrap();
    let sid = "S-1-5-21-123-456-789-1000";
    let backend = Manager::Windows {
        program: PathBuf::from("schtasks.exe"),
        task: "CodeAgent-test".into(),
        sid: sid.into(),
    };
    let marker = ownership::marker("test");
    let definition = format!(
        r#"<Task><RegistrationInfo><URI>\CodeAgent-test</URI><Description>{marker}</Description></RegistrationInfo><Principals><Principal id="CodeAgentLocalUser"><UserId>{sid}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals><Actions Context="CodeAgentLocalUser"><Exec><Command>server.exe</Command><Arguments>fixture</Arguments></Exec></Actions></Task>"#
    );
    let receipt = receipt::Receipt::new(directory.path());
    let expected = backend.definition_digest(&definition).unwrap();
    let registration = receipt::Registration {
        digest: expected.clone(),
        release_root: None,
    };
    receipt.publish(&registration).unwrap();
    let commands = RefCell::new(Vec::new());
    let deleted = Cell::new(false);
    let query_failed = Cell::new(false);
    let listed = Cell::new(None::<&[u8]>);
    let run = |_: &Path, args: &[&OsStr]| {
        commands
            .borrow_mut()
            .push(args[0].to_string_lossy().into_owned());
        if args[0] == "/Delete" {
            deleted.set(true);
        }
        Ok(true)
    };
    let query = |_: &Path, args: &[&OsStr]| {
        if args == ["/Query", "/FO", "CSV", "/NH"] {
            return Ok(listed.get().map(<[u8]>::to_vec));
        }
        assert_eq!(args, ["/Query", "/TN", "CodeAgent-test", "/XML"]);
        if !deleted.get() {
            return Ok(Some(definition.as_bytes().to_vec()));
        }
        if !query_failed.replace(true) {
            return Err(io::Error::other("query unavailable after delete"));
        }
        Ok(None)
    };
    let stops = Cell::new(0);
    let uninstall = || {
        windows_uninstall::uninstall(&backend, directory.path(), &expected, &run, &query, || {
            stops.set(stops.get() + 1);
            Ok(())
        })?;
        receipt.remove(&registration)
    };
    assert!(uninstall().is_err());
    assert_eq!(receipt.load().unwrap().as_ref(), Some(&registration));
    assert!(uninstall().is_err(), "查询失败不足以清除收据");
    listed.set(Some(b"\"\\CODEAGENT-test\",\"N/A\",\"Ready\"\r\n"));
    assert!(uninstall().is_err(), "同名任务无法确认所有权时保留收据");
    listed.set(Some(
        b"\"\\SomeFolder\\CodeAgent-test\",\"N/A\",\"Ready\"\r\n",
    ));
    let instance = fs::File::create(directory.path().join("service.lock")).unwrap();
    instance.try_lock().unwrap();
    assert!(uninstall().is_err(), "未退出的实例继续持有收据");
    assert_eq!(receipt.load().unwrap().as_ref(), Some(&registration));
    drop(instance);
    uninstall().unwrap();
    assert!(receipt.load().unwrap().is_none());
    assert_eq!(&*commands.borrow(), &["/Change", "/Delete"]);
    assert_eq!(stops.get(), 1);
}

#[test]
fn missing_unix_definition_does_not_prove_that_its_job_is_unregistered() {
    let temporary = tempfile::tempdir().unwrap();
    let manager = Manager::Systemd {
        file: temporary.path().join("codeagent-test.service"),
        unit: "codeagent-test.service".into(),
    };
    let unavailable = |_: &Path, _: &[&OsStr]| Ok(None);
    assert!(manager.unix_registration_absent(&unavailable).is_err());
    let loaded = |_: &Path, args: &[&OsStr]| {
        assert_eq!(
            args,
            [
                "--user",
                "list-units",
                "--all",
                "--plain",
                "--no-legend",
                "--no-pager"
            ]
        );
        Ok(Some(b"codeagent-test.service loaded active".to_vec()))
    };
    assert!(!manager.unix_registration_absent(&loaded).unwrap());
    let stale_definition = |_: &Path, args: &[&OsStr]| {
        Ok(Some(if args[1] == "list-unit-files" {
            b"codeagent-test.service disabled\n".to_vec()
        } else {
            b"other.service loaded active\n".to_vec()
        }))
    };
    assert!(!manager.unix_registration_absent(&stale_definition).unwrap());
    let unavailable_unit_files =
        |_: &Path, args: &[&OsStr]| Ok((args[1] == "list-units").then(Vec::new));
    assert!(
        manager
            .unix_registration_absent(&unavailable_unit_files)
            .is_err()
    );
    let absent = |_: &Path, _: &[&OsStr]| {
        Ok(Some(
            b"other.service loaded active\ncodeagent-test.service-extra.service loaded active\n"
                .to_vec(),
        ))
    };
    assert!(manager.unix_registration_absent(&absent).unwrap());
}

#[test]
fn uninstall_rejects_a_windows_task_still_registered_after_delete() {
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
    for retained in [true, false] {
        let deleted = Cell::new(false);
        let run = |_: &Path, args: &[&OsStr]| {
            assert_eq!(args, ["/Delete", "/TN", "CodeAgent-test", "/F"]);
            deleted.set(true);
            Ok(true)
        };
        let query = |_: &Path, args: &[&OsStr]| {
            assert_eq!(args, ["/Query", "/TN", "CodeAgent-test", "/XML"]);
            Ok((!deleted.get() || retained).then(|| definition.as_bytes().to_vec()))
        };
        assert_eq!(
            backend
                .apply(Action::Uninstall, None, &run, &query)
                .is_err(),
            retained
        );
        assert!(deleted.get());
    }
}

#[test]
fn uninstall_preserves_the_definition_if_launchctl_leaves_the_service_loaded() {
    let temporary = tempfile::tempdir().unwrap();
    let file = temporary.path().join("fixture.plist");
    let definition = format!("<!-- {} -->\n<plist/>", ownership::marker("fixture"));
    std::fs::write(&file, &definition).unwrap();
    let backend = Manager::Macos {
        file: file.clone(),
        service: "gui/501/local.codeagent.fixture".into(),
        domain: "gui/501".into(),
    };
    let run = |_: &Path, args: &[&OsStr]| {
        assert_eq!(args, ["bootout", "gui/501/local.codeagent.fixture"]);
        Ok(true)
    };
    let query = |_: &Path, args: &[&OsStr]| {
        assert_eq!(args, ["print", "gui/501/local.codeagent.fixture"]);
        Ok(Some(
            format!("job = {{\n    path = {}\n}}\n", file.display()).into_bytes(),
        ))
    };
    assert!(
        backend
            .apply(Action::Uninstall, None, &run, &query)
            .is_err()
    );
    assert_eq!(std::fs::read_to_string(file).unwrap(), definition);
}

#[test]
fn uninstall_restores_the_definition_if_systemd_still_loads_the_unit_after_reload() {
    let temporary = tempfile::tempdir().unwrap();
    let file = temporary.path().join("codeagent-test.service");
    let definition = format!("# {}\n[Unit]", ownership::marker("test"));
    std::fs::write(&file, &definition).unwrap();
    let backend = Manager::Systemd {
        file: file.clone(),
        unit: "codeagent-test.service".into(),
    };
    let run = |_: &Path, args: &[&OsStr]| {
        assert!(
            args == ["--user", "disable", "--now", "codeagent-test.service"]
                || args == ["--user", "daemon-reload"]
        );
        Ok(true)
    };
    let query = |_: &Path, args: &[&OsStr]| match args[2].to_str() {
        Some("--property=FragmentPath") => Ok(Some(format!("{}\n", file.display()).into_bytes())),
        Some("--property=DropInPaths") => Ok(Some(b"\n".to_vec())),
        Some("--property=NeedDaemonReload") => Ok(Some(b"no\n".to_vec())),
        _ => panic!("unexpected systemd query"),
    };
    assert!(
        backend
            .apply(Action::Uninstall, None, &run, &query)
            .is_err()
    );
    assert_eq!(std::fs::read_to_string(file).unwrap(), definition);
}
