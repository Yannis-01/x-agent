use cordis_plugin_sdk::Event;
use core_contracts::SessionId;
use session_state_contracts::{
    WorkCancelAction, WorkCancelDecision, WorkCancelRequest, WorkCancelWaterfall,
};

/// Waterfall 由 Session State 域发布，载荷区分取消本地资源与结算已删除 Prompt。
#[test]
fn work_cancel_waterfall_belongs_to_session_state() {
    assert_eq!(WorkCancelWaterfall::NAME, "session-state/work.cancel");
    let req = WorkCancelRequest {
        session_id: SessionId::from("sid"),
        work_id: "W1".into(),
        principal: "launcher".into(),
        action: WorkCancelAction::CancelUnconfirmed,
    };
    assert_eq!(req.work_id, "W1");
    assert_eq!(WorkCancelDecision::Removed, WorkCancelDecision::Removed);
}
