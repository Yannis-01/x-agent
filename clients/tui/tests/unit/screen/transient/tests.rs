use super::*;
use agent_contracts::SessionId;
use serde_json::{Value, json};

fn frame(kind: &str, sequence: i64, payload: Value) -> Event {
    Event {
        event_id: format!("live-{sequence}"),
        event_type: kind.into(),
        event_version: 1,
        durability: Durability::Transient,
        session_id: SessionId::from("s"),
        turn_id: Some("turn".into()),
        sequence: None,
        stream_sequence: Some(sequence),
        cursor: None,
        payload: Some(payload),
        payload_digest: None,
        occurred_at: "2026-11-22T00:00:00Z".into(),
    }
}

fn token(sequence: i64, version: i64, index: u64, text: &str) -> Event {
    frame(
        "Token",
        sequence,
        json!({"text":text,"token_index":index,"turn_state_version":version}),
    )
}

fn output(screen: &Screen<Vec<u8>>) -> &str {
    std::str::from_utf8(&screen.output).unwrap()
}

#[test]
fn renders_only_validated_token_and_fixed_progress_without_exposing_other_fields() {
    let mut screen = Screen::new("s".into(), Vec::new());
    let mut wrong_session = token(1, 2, 1, "session secret");
    wrong_session.session_id = "foreign".into();
    let mut forged_cursor = token(2, 2, 1, "durable marker");
    forged_cursor.sequence = Some(1);
    for invalid in [
        wrong_session,
        forged_cursor,
        token(3, 2, 1, &"x".repeat(MAX_TOKEN_BYTES + 1)),
        frame("Debug", 4, json!({"text":"unrecognized signal"})),
        frame("Token", 5, json!({"text_delta":"unvalidated legacy text"})),
        frame(
            "ToolProgress",
            6,
            json!({"operation":"tool argument","phase":"started"}),
        ),
        frame(
            "ToolProgress",
            7,
            json!({"operation":"uppercase","phase":"arbitrary result"}),
        ),
        frame(
            "ToolProgress",
            8,
            json!({"operation":"uppercase","phase":"started","arguments":"hidden file path"}),
        ),
    ] {
        screen.render_live(&invalid).unwrap();
    }
    assert!(output(&screen).is_empty());
    screen
        .render_live(&token(9, 2, 1, "回复\u{1b}[2J"))
        .unwrap();
    screen
        .render_live(&frame(
            "ToolProgress",
            10,
            json!({"operation":"save_artifact","phase":"approval_required"}),
        ))
        .unwrap();
    assert!(output(&screen).contains("临时回复 turn"));
    assert!(output(&screen).contains("回复�[2J"));
    assert!(!output(&screen).contains('\u{1b}'));
    assert!(output(&screen).contains("保存产物 · 等待审批"));
    assert_eq!(screen.sequence, 0);
}

#[test]
fn discards_duplicate_and_old_attempts_keeps_a_gap_boundary_and_resets_on_disconnect() {
    let mut screen = Screen::new("s".into(), Vec::new());
    screen.record_turn(
        "turn",
        TurnState {
            state: "Running".into(),
            state_version: 2,
        },
    );
    screen
        .render_live(&token(2, 2, 1, "first segment"))
        .unwrap();
    screen.render_live(&token(4, 2, 3, "later suffix")).unwrap();
    screen
        .render_live(&token(4, 2, 4, "duplicate stream position"))
        .unwrap();
    screen
        .render_live(&token(5, 2, 3, "duplicate index"))
        .unwrap();
    screen
        .render_live(&token(6, 1, 4, "stale version"))
        .unwrap();
    assert!(output(&screen).contains("有缺片，以下为连续后缀"));
    assert!(!output(&screen).contains("duplicate index"));
    assert!(!output(&screen).contains("duplicate stream position"));
    assert!(!output(&screen).contains("stale version"));

    screen.clear_live().unwrap();
    screen
        .render_live(&token(1, 2, 1, "fresh after reconnect"))
        .unwrap();
    assert!(output(&screen).contains("临时预览已清空"));
    assert!(output(&screen).contains("fresh after reconnect"));

    screen.record_turn(
        "turn",
        TurnState {
            state: "WaitingApproval".into(),
            state_version: 3,
        },
    );
    screen
        .render_live(&token(2, 2, 2, "late while waiting"))
        .unwrap();
    screen
        .render_live(&token(3, 4, 1, "newer before running fact"))
        .unwrap();
    assert!(!output(&screen).contains("late while waiting"));
    assert!(output(&screen).contains("newer before running fact"));

    screen.record_turn(
        "turn",
        TurnState {
            state: "Completed".into(),
            state_version: 5,
        },
    );
    screen.clear_live().unwrap();
    screen
        .render_live(&token(1, 6, 1, "after terminal state"))
        .unwrap();
    assert!(!output(&screen).contains("after terminal state"));
    assert_eq!(output(&screen).matches("临时预览已清空").count(), 1);
}
