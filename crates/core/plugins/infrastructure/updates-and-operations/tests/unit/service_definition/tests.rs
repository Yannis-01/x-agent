use super::*;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

fn allowed_bind() -> [IpAddr; 2] {
    [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ]
}

#[test]
fn release_service_definitions_pin_the_stable_launcher_and_separate_its_arguments() {
    let id = "a".repeat(32);
    let directory = "/home/user/Code & Agent/%app%";
    let executable = format!("{directory}/bin/codeagent-launcher");
    let mut unix = LaunchSpec::new(
        Platform::Systemd,
        &executable,
        "/home/user/data",
        "127.0.0.1:8765".parse().unwrap(),
        &allowed_bind(),
    )
    .unwrap()
    .with_release_root(Platform::Systemd, Some(directory))
    .unwrap();
    unix.installation = Some(&id);
    assert!(systemd::render(&unix).contains(
        r#"ExecStart=":/home/user/Code & Agent/%%app%%/bin/codeagent-launcher" "--root" "/home/user/Code & Agent/%%app%%" "--registered-service" "--" "--data-dir""#,
    ));
    assert!(macos::render(&unix).contains(
        "<string>--root</string><string>/home/user/Code &amp; Agent/%app%</string><string>--registered-service</string><string>--</string>",
    ));
    let windows_root = r"C:\Program Files\Code & Agent";
    let mut task = LaunchSpec::new(
        Platform::Windows,
        r"C:\Program Files\Code & Agent\bin\codeagent-launcher.exe",
        r"C:\Users\Local User\CodeAgent Data",
        "127.0.0.1:8765".parse().unwrap(),
        &allowed_bind(),
    )
    .unwrap()
    .with_release_root(Platform::Windows, Some(windows_root))
    .unwrap();
    task.installation = Some(&id);
    let xml = windows::render(&task, "S-1-5-21-1-2-3-4");
    assert!(xml.contains(
        r"<Command>C:\Program Files\Code &amp; Agent\bin\codeagent-launcher.exe</Command>"
    ));
    assert!(xml.contains(
        r"<Arguments>--root &quot;C:\Program Files\Code &amp; Agent&quot; --registered-service -- --data-dir "
    ));
}

#[test]
fn managed_platform_definitions_keep_public_options_as_separate_arguments() {
    let id = "a".repeat(32);
    let model = "loopback fast & safe";
    let linux_args = vec![
        "--profile".into(),
        "/home/user/Code Agent/main.yaml".into(),
        "--model".into(),
        model.into(),
    ];
    let mut linux = LaunchSpec::new(
        Platform::Systemd,
        "/home/user/codeagent-server",
        "/home/user/data",
        "127.0.0.1:8765".parse().unwrap(),
        &allowed_bind(),
    )
    .unwrap();
    linux.installation = Some(&id);
    linux.extra_arguments = &linux_args;
    let output = systemd::render(&linux);
    assert!(output.contains(
        r#""--profile" "/home/user/Code Agent/main.yaml" "--model" "loopback fast & safe""#
    ));
    let output = macos::render(&linux);
    assert!(output.contains("<string>/home/user/Code Agent/main.yaml</string>"));
    assert!(output.contains("<string>loopback fast &amp; safe</string>"));
    let win_args = vec![
        "--profile".into(),
        r"C:\User Files\CodeAgent\profile.yaml".into(),
        "--model".into(),
        model.into(),
    ];
    let mut windows = LaunchSpec::new(
        Platform::Windows,
        r"C:\CodeAgent\codeagent-server.exe",
        r"C:\Code Agent Data",
        "127.0.0.1:8765".parse().unwrap(),
        &allowed_bind(),
    )
    .unwrap();
    windows.installation = Some(&id);
    windows.extra_arguments = &win_args;
    let output = super::windows::render(&windows, "S-1-5-21-1-2-3-4");
    assert!(output.contains(r"--profile &quot;C:\User Files\CodeAgent\profile.yaml&quot; --model &quot;loopback fast &amp; safe&quot;"));
    assert!(output.contains(&format!(r"<URI>\CodeAgent-{id}</URI>")));
    assert!(!output.contains("CODEAGENT_MODEL_TOKEN"));
}

#[test]
fn windows_logon_task_uses_exact_user_least_privilege_and_no_shell() {
    let spec = LaunchSpec::new(
        Platform::Windows,
        r"C:\Program Files\CodeAgent & Tools\codeagent-server.exe",
        r"C:\Users\Local User\CodeAgent & Data\",
        "127.0.0.1:8765".parse().unwrap(),
        &allowed_bind(),
    )
    .unwrap();
    let sid = "S-1-5-21-123-456-789-1234";
    let task = windows::render(&spec, sid);
    assert_eq!(task.matches(&format!("<UserId>{sid}</UserId>")).count(), 2);
    assert!(task.contains("<LogonType>InteractiveToken</LogonType>"));
    assert!(task.contains("<RunLevel>LeastPrivilege</RunLevel>"));
    assert!(task.contains("<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>"));
    assert!(task.contains(
        r"<Command>C:\Program Files\CodeAgent &amp; Tools\codeagent-server.exe</Command>"
    ));
    assert!(task.contains(r"<Arguments>--data-dir &quot;C:\Users\Local User\CodeAgent &amp; Data\\&quot; --bind 127.0.0.1:8765 --windows-client-credentials</Arguments>"));
    for forbidden in [
        "CODEAGENT_BEARER_TOKEN",
        "powershell",
        "cmd.exe",
        "RestartOnFailure",
    ] {
        assert!(!task.contains(forbidden));
    }
}

#[test]
fn native_unix_definitions_preserve_special_characters_and_run_as_user() {
    let spec = LaunchSpec::new(
        Platform::Systemd,
        "/home/user/bin/codeagent-server",
        "/home/user/long & name/%DIR%/\"quoted\"/$data",
        "[::1]:8765".parse().unwrap(),
        &allowed_bind(),
    )
    .unwrap();
    let unit = systemd::render(&spec);
    assert!(unit.contains(r#"ExecStart=":/home/user/bin/codeagent-server" "--data-dir" "/home/user/long & name/%%DIR%%/\"quoted\"/$data" "--bind" "[::1]:8765""#));
    assert!(unit.contains("WantedBy=default.target"));
    assert!(unit.contains("Restart=no"));
    assert!(unit.contains("KillMode=mixed"));
    assert!(unit.contains("TimeoutStopSec=90s"));
    assert!(!unit.contains("User="));
    let plist = macos::render(&spec);
    assert!(
        plist
            .contains("<string>/home/user/long &amp; name/%DIR%/&quot;quoted&quot;/$data</string>")
    );
    assert!(plist.contains("<key>RunAtLoad</key><true/>"));
    assert!(plist.contains("<key>KeepAlive</key><false/>"));
    assert!(!plist.contains("EnvironmentVariables"));
}

#[test]
fn rejects_relative_remote_and_unstable_addresses_and_control_characters() {
    for (platform, program, data) in [
        (
            Platform::Windows,
            r"C:relative\codeagent-server.exe",
            r"C:\Data",
        ),
        (Platform::Windows, r"\\server\binary.exe", r"C:\Data"),
        (
            Platform::Windows,
            r"C:\CodeAgent\binary.exe",
            "C:\\data\nnew prompt",
        ),
        (Platform::Systemd, "/usr/bin/codeagent-server", "data"),
        (
            Platform::Macos,
            "/usr/bin/codeagent-server",
            "/tmp/../other",
        ),
        (
            Platform::Macos,
            "/usr/bin/codeagent-server",
            "/home/user/\u{ffff}",
        ),
    ] {
        assert!(
            LaunchSpec::new(
                platform,
                program,
                data,
                "127.0.0.1:8765".parse().unwrap(),
                &allowed_bind(),
            )
            .is_err()
        );
    }
    for address in [
        "0.0.0.0:8765",
        "127.0.0.1:0",
        "127.0.0.2:8765",
        "[::]:8765",
        "[::1%2]:8765",
    ] {
        assert!(
            LaunchSpec::new(
                Platform::Systemd,
                "/usr/bin/codeagent-server",
                "/tmp/data",
                address.parse().unwrap(),
                &allowed_bind(),
            )
            .is_err(),
            "accepted {address}"
        );
    }
}
