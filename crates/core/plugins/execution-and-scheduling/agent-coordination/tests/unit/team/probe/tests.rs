//! `auto` 的六个分支与显式请求的前置条件。
//!
//! 判定是纯函数，因此每个用例只构造一份能力快照，断言后端与降级原因；显式请求还要断言错误
//! 里的位置名与可操作提示。入口见 `src/team/probe.rs` 里的 `#[cfg(test)] #[path]`。

use agent_coordination_contracts::team::{RuntimeBackend, RuntimeLocation};

use super::*;

/// 一个"桌面交互 + 无任何分屏设施"的快照；用例按需覆盖字段。
fn desktop() -> HostEnvironment {
    HostEnvironment {
        interactive: true,
        inside_tmux: false,
        tmux_available: false,
        inside_iterm2: false,
        os: HostOs::Linux,
    }
}

#[test]
fn auto_without_any_host_degrades_to_in_process() {
    let selection =
        select_backend(RuntimeLocation::Auto, &desktop(), false, true).expect("auto never fails");

    assert_eq!(selection.backend, RuntimeBackend::InProcess);
    assert_eq!(selection.degraded, Some(DegradeReason::NoHost));
}

#[test]
fn auto_in_a_non_interactive_run_degrades_before_probing() {
    let environment = HostEnvironment {
        interactive: false,
        inside_tmux: true,
        tmux_available: true,
        ..desktop()
    };

    let selection =
        select_backend(RuntimeLocation::Auto, &environment, false, true).expect("auto never fails");

    assert_eq!(selection.backend, RuntimeBackend::InProcess);
    assert_eq!(selection.degraded, Some(DegradeReason::NonInteractive));
}

#[test]
fn auto_picks_tmux_inside_an_existing_tmux_session() {
    let environment = HostEnvironment {
        inside_tmux: true,
        tmux_available: true,
        ..desktop()
    };

    let selection =
        select_backend(RuntimeLocation::Auto, &environment, false, true).expect("auto never fails");

    assert_eq!(selection.backend, RuntimeBackend::Tmux);
    assert_eq!(selection.degraded, None);
}

#[test]
fn auto_prefers_iterm2_over_an_external_tmux_session() {
    let environment = HostEnvironment {
        inside_iterm2: true,
        tmux_available: true,
        os: HostOs::MacOs,
        ..desktop()
    };

    let selection =
        select_backend(RuntimeLocation::Auto, &environment, false, true).expect("auto never fails");

    assert_eq!(selection.backend, RuntimeBackend::Iterm2);
}

#[test]
fn iterm2_is_not_selected_on_other_platforms() {
    let environment = HostEnvironment {
        inside_iterm2: true,
        os: HostOs::Linux,
        ..desktop()
    };

    let selection =
        select_backend(RuntimeLocation::Auto, &environment, false, true).expect("auto never fails");

    assert_eq!(selection.backend, RuntimeBackend::InProcess);
    assert_eq!(selection.degraded, Some(DegradeReason::NoHost));
}

#[test]
fn auto_uses_an_external_tmux_session_when_tmux_is_installed() {
    let environment = HostEnvironment {
        tmux_available: true,
        ..desktop()
    };

    let selection =
        select_backend(RuntimeLocation::Auto, &environment, false, true).expect("auto never fails");

    assert_eq!(selection.backend, RuntimeBackend::Tmux);
}

#[test]
fn an_already_degraded_session_short_circuits_without_a_new_reason() {
    let environment = HostEnvironment {
        inside_tmux: true,
        tmux_available: true,
        ..desktop()
    };

    let selection =
        select_backend(RuntimeLocation::Auto, &environment, true, true).expect("auto never fails");

    assert_eq!(selection.backend, RuntimeBackend::InProcess);
    assert_eq!(selection.degraded, None);
}

#[test]
fn auto_degrades_when_no_member_host_is_configured() {
    let environment = HostEnvironment {
        inside_tmux: true,
        tmux_available: true,
        ..desktop()
    };

    let selection = select_backend(RuntimeLocation::Auto, &environment, false, false)
        .expect("auto never fails");

    assert_eq!(selection.backend, RuntimeBackend::InProcess);
    assert_eq!(selection.degraded, Some(DegradeReason::HostNotConfigured));
}

#[test]
fn an_explicit_in_process_request_never_probes() {
    let environment = HostEnvironment {
        inside_tmux: true,
        tmux_available: true,
        ..desktop()
    };

    let selection = select_backend(RuntimeLocation::InProcess, &environment, true, false)
        .expect("in-process is always available");

    assert_eq!(selection.backend, RuntimeBackend::InProcess);
    assert_eq!(selection.degraded, None);
}

#[test]
fn explicit_tmux_needs_tmux_and_never_degrades() {
    let error = select_backend(RuntimeLocation::Tmux, &desktop(), false, true)
        .expect_err("tmux is not installed");
    match &error {
        AgentCoordinationError::UnsupportedRuntime { location, hint } => {
            assert_eq!(location, "tmux");
            assert!(hint.as_deref().is_some_and(|hint| hint.contains("tmux")));
        }
        other => panic!("unexpected error: {other:?}"),
    }

    let environment = HostEnvironment {
        tmux_available: true,
        ..desktop()
    };
    let selection = select_backend(RuntimeLocation::Tmux, &environment, false, true)
        .expect("tmux is available");
    assert_eq!(selection.backend, RuntimeBackend::Tmux);
    assert_eq!(selection.degraded, None);
}

#[test]
fn explicit_iterm2_needs_macos_and_iterm2() {
    let error = select_backend(RuntimeLocation::Iterm2, &desktop(), false, true)
        .expect_err("iTerm2 is only available on macOS");
    match &error {
        AgentCoordinationError::UnsupportedRuntime { location, hint } => {
            assert_eq!(location, "iterm2");
            assert!(hint.as_deref().is_some_and(|hint| hint.contains("macOS")));
        }
        other => panic!("unexpected error: {other:?}"),
    }

    let environment = HostEnvironment {
        inside_iterm2: true,
        os: HostOs::MacOs,
        ..desktop()
    };
    let selection = select_backend(RuntimeLocation::Iterm2, &environment, false, true)
        .expect("iTerm2 is available");
    assert_eq!(selection.backend, RuntimeBackend::Iterm2);
}

#[test]
fn explicit_split_requests_are_refused_without_a_member_host() {
    for requested in [RuntimeLocation::Tmux, RuntimeLocation::Iterm2] {
        let environment = HostEnvironment {
            inside_tmux: true,
            tmux_available: true,
            inside_iterm2: true,
            os: HostOs::MacOs,
            ..desktop()
        };
        let error = select_backend(requested, &environment, false, false)
            .expect_err("no member host is configured");
        match &error {
            AgentCoordinationError::UnsupportedRuntime { hint, .. } => {
                assert!(
                    hint.as_deref()
                        .is_some_and(|hint| hint.contains("in-process"))
                );
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }
}

#[test]
fn degrade_reasons_have_stable_names() {
    assert_eq!(DegradeReason::NonInteractive.as_str(), "non_interactive");
    assert_eq!(DegradeReason::NoHost.as_str(), "no_host");
    assert_eq!(
        DegradeReason::HostNotConfigured.as_str(),
        "host_not_configured"
    );
}

#[test]
fn backend_names_match_the_contract_serialization() {
    assert_eq!(backend_name(RuntimeBackend::InProcess), "in_process");
    assert_eq!(backend_name(RuntimeBackend::Tmux), "tmux");
    assert_eq!(backend_name(RuntimeBackend::Iterm2), "iterm2");
    assert_eq!(
        serde_json::to_string(&RuntimeBackend::Tmux).expect("plain value"),
        "\"tmux\""
    );
}
