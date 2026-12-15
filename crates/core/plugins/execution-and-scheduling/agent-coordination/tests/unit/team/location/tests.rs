//! 运行位置层的判定：四种请求、降级标记短路、显式分屏被拒并带可操作提示、状态只读。
//!
//! 探测细节（`auto` 的六个分支）在 `probe` 的用例里逐条覆盖；这里只验证适配器怎么把
//! "探测快照 + 会话状态 + 宿主是否配置" 三样输入交给判定函数，以及解析结果怎么回传降级原因。
//! 入口见 `src/team/location.rs` 里的 `#[cfg(test)] #[path]`。

use std::sync::Arc;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::team::RuntimeBackend;

use super::*;
use crate::team::probe::{DegradeReason, HostOs, StaticProbe};

/// 四种请求，逐个用例都要问一遍。
const REQUESTS: [RuntimeLocation; 4] = [
    RuntimeLocation::Auto,
    RuntimeLocation::InProcess,
    RuntimeLocation::Tmux,
    RuntimeLocation::Iterm2,
];

/// 一个干净的会话状态：未降级、色轮已走过三格。
fn state() -> TeamSessionState {
    TeamSessionState {
        location_degraded: false,
        color_index: 3,
    }
}

#[test]
fn an_explicit_in_process_request_resolves_to_in_process() {
    let selection = ProbingLocation::conservative()
        .resolve_location(RuntimeLocation::InProcess, &state())
        .expect("in-process is always available");

    assert_eq!(selection.backend, RuntimeBackend::InProcess);
    assert_eq!(selection.degraded, None);
}

#[test]
fn auto_without_a_member_host_degrades_with_a_reason() {
    let state = state();
    let selection = ProbingLocation::conservative()
        .resolve_location(RuntimeLocation::Auto, &state)
        .expect("auto never fails");

    assert_eq!(selection.backend, RuntimeBackend::InProcess);
    assert_eq!(selection.degraded, Some(DegradeReason::HostNotConfigured));
    // 降级是由调用方记录的：本层只读状态，不会自己置位。
    assert!(!state.location_degraded);
}

#[test]
fn an_already_degraded_session_stays_in_process_without_a_new_reason() {
    let state = TeamSessionState {
        location_degraded: true,
        ..state()
    };

    let selection = ProbingLocation::conservative()
        .resolve_location(RuntimeLocation::Auto, &state)
        .expect("a degraded session is not an error");

    assert_eq!(selection.backend, RuntimeBackend::InProcess);
    // 已降级的会话不再探测、也不再重复通知：没有新的降级原因。
    assert_eq!(selection.degraded, None);
}

#[test]
fn explicit_tmux_is_refused_with_an_actionable_hint() {
    let error = ProbingLocation::conservative()
        .resolve_location(RuntimeLocation::Tmux, &state())
        .expect_err("no split-pane member host is configured");

    match &error {
        AgentCoordinationError::UnsupportedRuntime { location, hint } => {
            assert_eq!(location, "tmux");
            let hint = hint.as_deref().expect("the refusal must carry a hint");
            assert!(!hint.is_empty());
            assert!(hint.contains("in-process"));
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(error.code(), "unsupported_runtime");
    assert!(error.to_string().contains("tmux"));
}

#[test]
fn explicit_iterm2_is_refused_too() {
    let error = ProbingLocation::conservative()
        .resolve_location(RuntimeLocation::Iterm2, &state())
        .expect_err("no split-pane member host is configured");

    assert_eq!(error.code(), "unsupported_runtime");
    match &error {
        AgentCoordinationError::UnsupportedRuntime { location, hint } => {
            assert_eq!(location, "iterm2");
            assert!(hint.is_some());
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn an_explicit_split_request_is_never_downgraded_silently() {
    let adapter = ProbingLocation::conservative();
    for requested in [RuntimeLocation::Tmux, RuntimeLocation::Iterm2] {
        let error = adapter
            .resolve_location(requested, &state())
            .expect_err("explicit split-pane requests are refused");
        assert_eq!(error.code(), "unsupported_runtime");
    }
}

#[test]
fn resolving_a_location_never_mutates_the_session_state() {
    let adapter = ProbingLocation::conservative();

    for requested in REQUESTS {
        // 签名只拿共享引用，因此本层没有写状态的路径：用例把这一点固定下来，解析前后状态相等。
        let before = state();
        let _ = adapter.resolve_location(requested, &before);
        assert_eq!(before, state(), "{requested:?} must not change the state");
    }
}

#[test]
fn a_configured_host_picks_tmux_when_the_snapshot_is_inside_tmux() {
    let probe = StaticProbe(HostEnvironment {
        interactive: true,
        inside_tmux: true,
        tmux_available: true,
        inside_iterm2: false,
        os: HostOs::Linux,
    });
    let adapter = ProbingLocation::new(Arc::new(probe), true);

    let selection = adapter
        .resolve_location(RuntimeLocation::Auto, &state())
        .expect("auto never fails");

    assert_eq!(selection.backend, RuntimeBackend::Tmux);
    assert_eq!(selection.degraded, None);
}
