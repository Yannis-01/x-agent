//! `teammateMode` 的解析：四个合法取值、常见写法、非法值原样拒绝。
//!
//! 入口见 `src/team/mode.rs` 里的 `#[cfg(test)] #[path]`。

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::team::RuntimeLocation;

use super::*;

#[test]
fn the_default_mode_is_auto() {
    assert_eq!(DEFAULT_TEAMMATE_MODE, RuntimeLocation::Auto);
}

#[test]
fn snake_case_and_kebab_case_in_process_are_the_same_value() {
    assert_eq!(
        parse_teammate_mode("in_process").expect("contract spelling"),
        RuntimeLocation::InProcess
    );
    assert_eq!(
        parse_teammate_mode("in-process").expect("command-line spelling"),
        RuntimeLocation::InProcess
    );
}

#[test]
fn parsing_ignores_case_and_surrounding_whitespace() {
    assert_eq!(
        parse_teammate_mode("  iTerm2 ").expect("case-insensitive"),
        RuntimeLocation::Iterm2
    );
    assert_eq!(
        parse_teammate_mode("AUTO").expect("case-insensitive"),
        RuntimeLocation::Auto
    );
}

#[test]
fn every_contract_value_round_trips_through_its_name() {
    for location in [
        RuntimeLocation::Auto,
        RuntimeLocation::InProcess,
        RuntimeLocation::Tmux,
        RuntimeLocation::Iterm2,
    ] {
        let name = teammate_mode_name(location);
        assert_eq!(
            parse_teammate_mode(name).expect("the name parses back"),
            location,
            "{location:?} must round-trip through {name}"
        );
        // 名字必须与契约序列化一致：配置、档案与提示里只有一个写法。
        assert_eq!(
            serde_json::to_string(&location).expect("plain value"),
            format!("\"{name}\"")
        );
    }
}

#[test]
fn an_unknown_mode_is_refused_with_the_original_input() {
    for raw in ["inproc", "tmux2", "", "  "] {
        let error = parse_teammate_mode(raw).expect_err("unknown values are refused");
        match &error {
            AgentCoordinationError::InvalidMode { mode } => {
                assert_eq!(mode, raw.trim());
            }
            other => panic!("unexpected error: {other:?}"),
        }
        assert_eq!(error.code(), "invalid_mode");
    }
}
