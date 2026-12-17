//! 回调外活跃会话的按实例过滤。

use super::*;
use core_contracts::SessionId;

#[test]
fn ut_active_session_is_filtered_by_workspace() {
    let active = CoreActiveSession {
        session_id: SessionId::from("s-1"),
        cwd: Path::new("/work/project").to_path_buf(),
    };

    assert!(active_for_workspace(Some(&active), "/work").is_some());
    assert!(active_for_workspace(Some(&active), "/other").is_none());
    assert!(active_for_workspace(None, "/work").is_none());
}
