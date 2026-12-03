use super::windows;

#[test]
fn an_unrelated_process_handle_is_never_adopted_as_a_job_member() {
    let job = windows::new_job().unwrap();
    // SAFETY: the current-process pseudo handle is borrowed and has query access.
    let unrelated = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcess() };
    assert!(!windows::member_belongs(&job, unrelated).unwrap());
}
