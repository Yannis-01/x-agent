use super::{Command, Startup};
use agent_contracts::ApprovalDecisionKind;

#[test]
fn maintenance_is_a_separate_sessionless_entry_point() {
    assert!(matches!(
        Startup::parse(&["maintenance".into()]),
        Ok(Startup::Maintenance)
    ));
    assert!(Startup::parse(&["maintenance".into(), "cached-session".into()]).is_err());
    assert!(matches!(
        Startup::parse(&["open".into(), "session-1".into()]),
        Ok(Startup::Open(_))
    ));
}

#[test]
fn parses_notification_inbox_actions() {
    assert!(matches!(
        Command::parse("/notifications"),
        Ok(Command::Notifications(false))
    ));
    assert!(matches!(
        Command::parse("/notifications next"),
        Ok(Command::Notifications(true))
    ));
    assert!(matches!(
        Command::parse("/notification-read notice-1"),
        Ok(Command::ReadNotification("notice-1"))
    ));
    assert!(Command::parse("/notification-read").is_err());
}

#[test]
fn parses_explicit_artifact_listing_only() {
    assert!(matches!(
        Command::parse("/artifacts"),
        Ok(Command::Artifacts(false))
    ));
    assert!(matches!(
        Command::parse("/artifacts next"),
        Ok(Command::Artifacts(true))
    ));
    assert!(Command::parse("/artifacts session-other").is_err());
}

#[test]
fn parses_commands_without_rewriting_user_text() {
    assert!(matches!(
        Command::parse(" 你好 "),
        Ok(Command::Submit(" 你好 "))
    ));
    assert!(matches!(
        Command::parse("//quit"),
        Ok(Command::Submit("/quit"))
    ));
    assert!(matches!(
        Command::parse("/cancel turn-1"),
        Ok(Command::Cancel("turn-1"))
    ));
    assert!(matches!(
        Command::parse("/cancel session-with space-turn-1"),
        Ok(Command::Cancel("session-with space-turn-1"))
    ));
    assert!(Command::parse("/cancel").is_err());
}

#[test]
fn approval_requires_an_explicit_decision_on_its_own_command() {
    assert!(matches!(Command::parse("/approval"), Ok(Command::Approval)));
    for (input, expected) in [
        ("yes", ApprovalDecisionKind::Approved),
        ("deny", ApprovalDecisionKind::Denied),
        ("cancel", ApprovalDecisionKind::Cancelled),
    ] {
        let command = format!("/approval {input}");
        assert!(
            matches!(Command::parse(&command), Ok(Command::DecideApproval(actual)) if actual == expected)
        );
    }
    assert!(matches!(Command::parse("yes"), Ok(Command::Submit("yes"))));
    assert!(Command::parse("/approval yes turn-1").is_err());
    assert!(Command::parse("/approval approve").is_err());
}
