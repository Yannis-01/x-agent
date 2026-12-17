//! context-dtb 业务组件的行为：`enabled` 短路、三个事件入口的注入、wave batching、子代理隔离、
//! 会话状态回收与遥测（`dtb.session_start` / `dtb.checkpoint` 与 `NO_LOG_CHECKPOINTS`）。

use std::sync::{Arc, Mutex};

use context_management_contracts::SessionId;
use context_management_contracts::context::context_dtb::{
    CheckpointPhase, DtbTelemetry, DynamicTurnConfig,
};

use super::*;

/// 主会话 ID。
const SESSION: &str = "session-main";

/// 子代理会话 ID。
const AGENT: &str = "session-agent";

/// 记录遥测的假端口。
#[derive(Default)]
struct RecordingTelemetry {
    /// 收到的遥测事件。
    events: Mutex<Vec<DtbTelemetry>>,
}

impl DtbTelemetrySink for RecordingTelemetry {
    fn emit(&self, telemetry: &DtbTelemetry) {
        self.events.lock().unwrap().push(telemetry.clone());
    }
}

impl RecordingTelemetry {
    fn take(&self) -> Vec<DtbTelemetry> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }

    fn len(&self) -> usize {
        self.events.lock().unwrap().len()
    }
}

fn enabled_config() -> DynamicTurnConfig {
    DynamicTurnConfig {
        enabled: true,
        ..DynamicTurnConfig::default()
    }
}

fn component(config: DynamicTurnConfig) -> (ContextDtb, Arc<RecordingTelemetry>) {
    let recorder = Arc::new(RecordingTelemetry::default());
    let dtb = ContextDtb::with_ports(config, recorder.clone());
    (dtb, recorder)
}

fn sid(name: &str) -> SessionId {
    SessionId::from(name)
}

/// 连续 `turns` 轮工具调用（每轮一次，间隔足够大以避开波次窗口）。
fn drive_turns(
    dtb: &ContextDtb,
    session: &SessionId,
    turns: u32,
    start_ms: u64,
) -> Vec<Option<String>> {
    (0_u32..turns)
        .map(|index| {
            let at = start_ms + u64::from(index) * 3_000_u64;
            dtb.on_turn_end_at(session, &[format!("call-{index}")], at)
        })
        .collect()
}

#[test]
fn enabled_default_is_false() {
    assert!(!DynamicTurnConfig::default().enabled);
    let (dtb, _) = component(DynamicTurnConfig::default());
    assert!(!dtb.enabled());
}

#[test]
fn disabled_component_short_circuits_every_entry() {
    let (dtb, recorder) = component(DynamicTurnConfig::default());
    let session = sid(SESSION);
    assert!(dtb.on_session_created(&session, None).is_none());
    assert!(dtb.on_user_input(&session).is_none());
    assert!(dtb.on_turn_end(&session, &["call-1".to_owned()]).is_none());
    assert_eq!(recorder.len(), 0_usize);
    assert_eq!(dtb.tracker_snapshot(SESSION), None);
}

#[test]
fn new_session_created_injects_guidance_and_declares_the_budget() {
    let (dtb, recorder) = component(enabled_config());
    let session = sid(SESSION);
    let guidance = dtb.on_session_created(&session, None);
    let guidance = guidance.expect("新会话要注入启动指引");
    assert!(!guidance.is_empty());
    let events = recorder.take();
    assert_eq!(events.len(), 1_usize);
    assert_eq!(events[0].event, "dtb.session_start");
    assert_eq!(events[0].budget, Some(25_u32));
}

#[test]
fn state_restored_clears_the_stale_state() {
    let (dtb, _) = component(enabled_config());
    let session = sid(SESSION);
    dtb.on_session_created(&session, None);
    drive_turns(&dtb, &session, 3_u32, 1_000_u64);
    assert_eq!(
        dtb.tracker_snapshot(SESSION).map(|state| state.tool_turns),
        Some(3_u32)
    );
    // 恢复会话前清掉同进程里的陈迹状态：计数从零开始，且不注入 guidance。
    dtb.on_session_restored(&session);
    assert_eq!(dtb.tracker_snapshot(SESSION), None);
}

#[test]
fn subagent_session_created_merges_guidances_and_isolates_state() {
    let (dtb, recorder) = component(enabled_config());
    let main = sid(SESSION);
    let agent = sid(AGENT);
    assert!(dtb.on_session_created(&main, None).is_some());
    let merged = dtb
        .on_session_created(&agent, Some("agent-1"))
        .expect("子代理会话合并注入");
    assert!(merged.contains('\n'), "合并串包含两段指引");
    assert_eq!(recorder.take().len(), 2_usize);
    // 子代理会话的 conversation_turns 独立累计。
    assert_eq!(
        dtb.tracker_snapshot(AGENT)
            .map(|state| state.conversation_turns),
        Some(1_u32)
    );
    assert_eq!(
        dtb.tracker_snapshot(SESSION)
            .map(|state| state.conversation_turns),
        Some(0_u32)
    );
}

#[test]
fn subagent_start_resets_the_previous_window_and_wave() {
    let (dtb, recorder) = component(enabled_config());
    let agent = sid(AGENT);
    drive_turns(&dtb, &agent, 13_u32, 1_000_u64);
    assert!(dtb.on_session_created(&agent, Some("agent-1")).is_some());
    let state = dtb.tracker_snapshot(AGENT).unwrap();
    assert_eq!(state.conversation_turns, 1_u32);
    assert_eq!(state.tool_turns, 0_u32);
    assert_eq!(state.last_reminder_phase, 0_u32);
    assert_eq!(recorder.take().last().unwrap().tool_turns, 0_u32);
    // 与上次调用仅隔 1 毫秒，新窗口仍应从第一波开始。
    assert!(
        dtb.on_turn_end_at(&agent, &["Read".into()], 37_001_u64)
            .is_none()
    );
    assert_eq!(dtb.tracker_snapshot(AGENT).unwrap().tool_turns, 1_u32);
}

#[test]
fn user_input_resets_the_window_and_counts_the_turn() {
    let (dtb, _) = component(enabled_config());
    let session = sid(SESSION);
    drive_turns(&dtb, &session, 3_u32, 1_000_u64);
    assert_eq!(
        dtb.tracker_snapshot(SESSION).map(|state| state.tool_turns),
        Some(3_u32)
    );
    let guidance = dtb.on_user_input(&session).expect("用户输入注入初始策略");
    assert!(!guidance.is_empty());
    let state = dtb.tracker_snapshot(SESSION).expect("state");
    assert_eq!(state.tool_turns, 0_u32, "用户输入重置工具窗口");
    assert_eq!(state.conversation_turns, 1_u32);
}

#[test]
fn turn_end_merges_parallel_calls_into_one_wave() {
    let (dtb, _) = component(enabled_config());
    let session = sid(SESSION);
    // 同一轮里的并行调用只计一次。
    dtb.on_turn_end_at(&session, &["a".to_owned(), "b".to_owned()], 1_000_u64);
    assert_eq!(
        dtb.tracker_snapshot(SESSION).map(|state| state.tool_turns),
        Some(1_u32)
    );
    // 窗口内的下一轮不计数。
    assert!(
        dtb.on_turn_end_at(&session, &["c".to_owned()], 2_000_u64)
            .is_none()
    );
    assert_eq!(
        dtb.tracker_snapshot(SESSION).map(|state| state.tool_turns),
        Some(1_u32)
    );
    // 超出窗口后开启新波次。
    dtb.on_turn_end_at(&session, &["d".to_owned()], 3_500_u64);
    assert_eq!(
        dtb.tracker_snapshot(SESSION).map(|state| state.tool_turns),
        Some(2_u32)
    );
}

#[test]
fn turn_end_without_calls_is_skipped() {
    let (dtb, recorder) = component(enabled_config());
    let session = sid(SESSION);
    assert!(dtb.on_turn_end_at(&session, &[], 1_000_u64).is_none());
    assert_eq!(recorder.len(), 0_usize);
    assert_eq!(dtb.tracker_snapshot(SESSION), None);
}

#[test]
fn first_window_checkpoint_emits_guidance_and_telemetry() {
    let (dtb, recorder) = component(enabled_config());
    let session = sid(SESSION);
    // 默认 initial=25：第 13 轮命中 midpoint。
    let results = drive_turns(&dtb, &session, 13_u32, 1_000_u64);
    assert!(results[12].is_some(), "第 13 轮注入 midpoint 提醒");
    let events = recorder.take();
    assert!(
        events.iter().any(|event| event.event == "dtb.checkpoint"),
        "checkpoint 要走遥测"
    );
    assert_eq!(
        dtb.tracker_snapshot(SESSION)
            .map(|state| state.last_reminder_phase),
        Some(CheckpointPhase::Midpoint.code())
    );
}

#[test]
fn pre_extension_and_reserve_critical_skip_telemetry() {
    let config = DynamicTurnConfig {
        enabled: true,
        initial_budget: 4_u32,
        additional_budget: 100_u32,
    };
    let (dtb, recorder) = component(config);
    let session = sid(SESSION);
    // initial=4：第 2 轮 midpoint、第 3 轮 pre_extension、第 4 轮激活储备。
    let results = drive_turns(&dtb, &session, 4_u32, 1_000_u64);
    assert!(results[1].is_some(), "第 2 轮命中 midpoint");
    assert!(results[2].is_some(), "pre_extension 要注入提醒");
    let events = recorder.take();
    let checkpoints: Vec<_> = events
        .iter()
        .filter(|event| event.event == "dtb.checkpoint")
        .collect();
    // 只有 midpoint 与 reserve_start 打点：pre_extension（第 3 轮）不产生事件。
    assert_eq!(checkpoints.len(), 2_usize, "pre_extension 不打点");
    assert!(
        checkpoints
            .iter()
            .any(|event| event.phase == Some("normal"))
    );
    assert!(
        checkpoints
            .iter()
            .any(|event| event.phase == Some("extension"))
    );
}

#[test]
fn subagent_turn_end_counts_without_injecting_guidance() {
    let (dtb, _) = component(enabled_config());
    let agent = sid(AGENT);
    dtb.on_session_created(&agent, Some("agent-1"));
    let results = drive_turns(&dtb, &agent, 13_u32, 1_000_u64);
    assert!(results.iter().all(Option::is_none), "子代理只计数不提醒");
    assert_eq!(
        dtb.tracker_snapshot(AGENT).map(|state| state.tool_turns),
        Some(13_u32)
    );
}

#[test]
fn conversations_are_isolated() {
    let (dtb, _) = component(enabled_config());
    let first = sid("session-a");
    let second = sid("session-b");
    drive_turns(&dtb, &first, 5_u32, 1_000_u64);
    drive_turns(&dtb, &second, 2_u32, 1_000_u64);
    assert_eq!(
        dtb.tracker_snapshot("session-a")
            .map(|state| state.tool_turns),
        Some(5_u32)
    );
    assert_eq!(
        dtb.tracker_snapshot("session-b")
            .map(|state| state.tool_turns),
        Some(2_u32)
    );
}

#[test]
fn forget_session_drops_state() {
    let (dtb, _) = component(enabled_config());
    let session = sid(SESSION);
    dtb.on_session_created(&session, Some("agent-1"));
    drive_turns(&dtb, &session, 2_u32, 1_000_u64);
    dtb.forget_session(&session);
    assert_eq!(dtb.tracker_snapshot(SESSION), None);
}

#[test]
fn missing_tool_calls_never_panic_on_unknown_session() {
    let (dtb, _) = component(enabled_config());
    let unknown = sid("session-unknown");
    assert!(
        dtb.on_turn_end_at(&unknown, &["x".to_owned()], 1_000_u64)
            .is_none()
    );
    assert_eq!(
        dtb.tracker_snapshot("session-unknown")
            .map(|state| state.tool_turns),
        Some(1_u32)
    );
}
