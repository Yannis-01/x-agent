use super::{Command, Startup};
use core_contracts::ApprovalDecisionKind;

#[test]
fn an_asset_name_the_catalogues_accept_reaches_the_server() {
    // The asset validators allow any ASCII alphanumeric, so an installed
    // command or skill may be called `Deploy` or `TEAM:Fix`. The TUI must not
    // reject such a name before it reaches the server registry.
    for line in ["/Deploy", "/Deploy now", "/TEAM:Fix 42", "/Skill_2"] {
        assert!(
            matches!(Command::parse(line), Ok(Command::Slash(_))),
            "{line} should be forwarded as a slash command"
        );
    }
    // Text that is not a command name is still kept local.
    assert!(Command::parse("/deploy/now").is_err());
    assert!(Command::parse("/ deploy").is_err());
}

#[test]
fn update_with_a_bad_argument_is_a_usage_error_not_a_plugin_command() {
    // If a plugin contributes a command named `update`, a mistyped argument
    // must not run it: `/update` is reserved and wrong usage stays local.
    assert!(Command::parse("/update chcek").is_err());
    assert!(Command::parse("/update --forc").is_err());
    // Valid update actions still parse as the built-in.
    assert!(matches!(
        Command::parse("/update check"),
        Ok(Command::Update(crate::product_update::Action::Check))
    ));
}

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
fn unknown_slash_commands_are_forwarded_to_the_server_registry() {
    // Skills and commands are addressed by their own names.
    assert!(matches!(
        Command::parse("/safe-edit"),
        Ok(Command::Slash("/safe-edit"))
    ));
    assert!(matches!(
        Command::parse("/team:fix 42"),
        Ok(Command::Slash("/team:fix 42"))
    ));
    // Built-in commands keep their local handling, including usage errors.
    assert!(matches!(Command::parse("/status"), Ok(Command::Status)));
    assert!(Command::parse("/cancel").is_err());
    assert!(Command::parse("/approval yes turn-1").is_err());
    assert!(Command::parse("/artifacts session-other").is_err());
    // Paths and invalid names are still rejected locally. A name may contain
    // uppercase letters (the catalogues accept them), so `/Bad Name` is the
    // command `Bad` with the argument `Name` and is forwarded; what stays
    // local is a name that is not a plain identifier, or no name at all.
    assert!(Command::parse("/a/b").is_err());
    assert!(Command::parse("/Bad/Name").is_err());
    assert!(Command::parse("/Bad-Name!").is_err());
    assert!(Command::parse("/ deploy").is_err());
    assert!(Command::parse("/").is_err());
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
