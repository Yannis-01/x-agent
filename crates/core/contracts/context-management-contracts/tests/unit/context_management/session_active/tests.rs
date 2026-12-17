//! 进程级活跃会话服务的行为。

use super::*;

#[test]
fn active_session_service_round_trips_current_value() {
    let service = ActiveSessionService::default();
    let active = ActiveSession {
        session_id: SessionId::from("session-1"),
        cwd: PathBuf::from("D:/work"),
    };

    assert_eq!(service.current(), None);
    service.set(Some(active.clone()));
    assert_eq!(service.current(), Some(active));
    service.set(None);
    assert_eq!(service.current(), None);
}
