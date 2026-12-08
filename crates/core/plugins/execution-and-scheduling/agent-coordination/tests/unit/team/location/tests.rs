//! `InProcessLocation` 的运行位置判定：四种请求、降级标记短路、显式分屏被拒、状态只读。
//!
//! 运行位置层没有上游服务，也不做任何探测：它只把"用户请求的位置"翻译成"本期真实可用的后端"，
//! 因此全部用例都是纯函数级别的断言。入口见 `src/team/location.rs` 里的 `#[cfg(test)] #[path]`。

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::team::{RuntimeBackend, RuntimeLocation};

use super::*;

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
    let backend = InProcessLocation
        .resolve_location(RuntimeLocation::InProcess, &state())
        .expect("the only finished backend is always available");

    assert_eq!(backend, RuntimeBackend::InProcess);
}

#[test]
fn auto_resolves_to_in_process_without_flagging_a_degradation() {
    let state = state();
    let backend = InProcessLocation
        .resolve_location(RuntimeLocation::Auto, &state)
        .expect("auto never fails");

    assert_eq!(backend, RuntimeBackend::InProcess);
    // 降级是由调用方记录的：本层只读状态，不会自己置位。
    assert!(!state.location_degraded);
}

#[test]
fn an_already_degraded_session_still_resolves_in_process() {
    let state = TeamSessionState {
        location_degraded: true,
        ..state()
    };

    // 已降级的会话不再探测、不再报错：直接按进程内执行。
    let backend = InProcessLocation
        .resolve_location(RuntimeLocation::Auto, &state)
        .expect("a degraded session is not an error");

    assert_eq!(backend, RuntimeBackend::InProcess);
}

#[test]
fn explicit_tmux_is_refused_with_the_lowercase_location_name() {
    let error = InProcessLocation
        .resolve_location(RuntimeLocation::Tmux, &state())
        .expect_err("a split-pane backend is not available in this release");

    // 文案里的位置名是契约的序列化取值（`snake_case`），用户照着它就能报告问题。
    assert_eq!(
        error,
        AgentCoordinationError::UnsupportedRuntime {
            location: "tmux".to_owned(),
        }
    );
    assert!(error.to_string().contains("tmux"));
}

#[test]
fn explicit_iterm2_is_refused_too() {
    let error = InProcessLocation
        .resolve_location(RuntimeLocation::Iterm2, &state())
        .expect_err("a split-pane backend is not available in this release");

    assert_eq!(
        error,
        AgentCoordinationError::UnsupportedRuntime {
            location: "iterm2".to_owned(),
        }
    );
    assert!(error.to_string().contains("iterm2"));
}

#[test]
fn an_explicit_split_request_is_never_downgraded_silently() {
    // 显式请求分屏必须失败：静默改走进程内会让用户以为成员跑在独立终端里。
    let adapter = InProcessLocation;
    for requested in [RuntimeLocation::Tmux, RuntimeLocation::Iterm2] {
        let error = adapter
            .resolve_location(requested, &state())
            .expect_err("explicit split-pane requests are refused");
        assert_eq!(error.code(), "unsupported_runtime");
    }
}

#[test]
fn resolving_a_location_never_mutates_the_session_state() {
    let adapter = InProcessLocation;

    for requested in REQUESTS {
        // 签名只拿共享引用，因此本层没有写状态的路径；用例把这一点固定下来：解析前后状态相等，
        // 结果里也不会回传"这次降级了"（降级只由调用方记录）。
        let before = state();
        let _ = adapter.resolve_location(requested, &before);
        assert_eq!(before, state(), "{requested:?} must not change the state");
    }
}
