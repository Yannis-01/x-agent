use context_management_contracts::session_management::service::compact::CompactService;
use cordis_rs::Service;

/// 上下文装配必须在挂载手动压缩前提供唯一的会话队列服务。
#[test]
fn state_is_mounted_once_before_compact() {
    let plan = core_bootstrap_plan::plan();
    let entries = core_bootstrap_plan::context_compaction_segment(&plan).unwrap();
    let ids: Vec<_> = entries
        .iter()
        .map(|entry| entry.plugin_id.as_str())
        .collect();
    let state = ids.iter().position(|&id| id == "session_state").unwrap();
    let compact = ids
        .iter()
        .position(|&id| id == CompactService::NAME)
        .unwrap();
    assert!(state < compact);
    assert_eq!(ids.iter().filter(|&&id| id == "session_state").count(), 1);
}
