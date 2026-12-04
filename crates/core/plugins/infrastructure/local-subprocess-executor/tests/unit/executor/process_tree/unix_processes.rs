use super::*;

#[test]
fn stat_parser_handles_unusual_command_names_and_keeps_live_states_distinct() {
    for state in *b"SRDTZX" {
        let line = format!(
            "456 (a command ) with ( spaces)) {} 123 789 999 0",
            state as char
        );
        assert_eq!(group_and_state(line.as_bytes()).unwrap(), (789, state));
        assert_eq!(exited(state), matches!(state, b'Z' | b'X'));
    }
    for invalid in [
        b"".as_slice(),
        b"4 no comm",
        b"4 (x) S 1 nope",
        b"4 (x) 1 2",
    ] {
        assert!(group_and_state(invalid).is_err());
    }
}

#[test]
fn a_real_live_current_process_group_is_never_reported_exited() {
    // SAFETY: getpgrp reads only this isolated test process's current group.
    let group = unsafe { libc::getpgrp() } as u32;
    assert!(group_has_live_process(group).unwrap());
}

#[test]
fn a_zombie_leaders_thread_count_is_required_before_accepting_missing_task_entries() {
    let mut fields = vec!["0"; 20];
    fields[0] = "Z";
    fields[2] = "789";
    fields[17] = "2";
    let stat = format!("456 (zombie leader)) {}", fields.join(" "));
    assert_eq!(thread_count(stat.as_bytes()).unwrap(), 2);
    fields[17] = "1";
    let stat = format!("456 (zombie leader)) {}", fields.join(" "));
    assert_eq!(thread_count(stat.as_bytes()).unwrap(), 1);
    for invalid in [b"456 (x) Z 1 789".as_slice(), b"456 no comm"] {
        assert!(thread_count(invalid).is_err());
    }
}

#[test]
fn hidden_or_incompatible_proc_views_cannot_prove_an_empty_group() {
    let normal = "20 1 0:5 / /proc rw - proc proc rw,hidepid=0\n";
    assert!(validate_mountinfo(normal).is_ok());
    assert!(validate_mountinfo(&normal.replace("hidepid=0", "hidepid=2")).is_err());
    assert!(validate_mountinfo(&normal.replace("hidepid=0", "hidepid=ptraceable")).is_err());
    assert!(
        validate_mountinfo(&format!(
            "{normal}21 20 0:6 / /proc/123 rw - tmpfs tmpfs rw\n"
        ))
        .is_err()
    );
    assert!(
        validate_mountinfo(&format!(
            "{normal}21 20 0:6 / /proc/123/task rw - tmpfs tmpfs rw\n"
        ))
        .is_err()
    );
    assert!(validate_mountinfo(&normal.replace("- proc proc", "- tmpfs tmpfs")).is_err());
    assert!(validate_mountinfo("20 1 0:5 / /elsewhere rw - proc proc rw\n").is_err());
}

#[test]
fn equal_numeric_pids_do_not_hide_a_parent_namespace_view() {
    assert!(validate_pid_namespace("Name:\tfixture\nNSpid:\t123\n", 123).is_ok());
    assert!(validate_pid_namespace("NSpid:\t123\t123\n", 123).is_err());
    assert!(validate_pid_namespace("NSpid:\t456\t123\n", 123).is_err());
    assert_eq!(
        validate_pid_namespace("Name:\tfixture\n", 123)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::Unsupported
    );
}
