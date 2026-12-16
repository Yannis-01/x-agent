use super::*;

/// UT: Sharing an interactive process does not change its launch context.
#[test]
fn ut_only_private_print_launch_is_non_interactive() {
    assert_eq!(launch_mode(true), LaunchMode::NonInteractiveCli);
    assert_eq!(launch_mode(false), LaunchMode::Interactive);
}
