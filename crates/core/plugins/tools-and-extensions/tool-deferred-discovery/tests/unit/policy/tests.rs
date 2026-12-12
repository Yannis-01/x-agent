use crate::policy::{DISABLE_EXPERIMENTAL_BETAS, ENABLE_TOOL_SEARCH, EnvToolDeferralPolicy};
use core_contracts::{ModelRef, SessionId};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use tool_deferred_discovery_contracts::ContextWindowReader;
use tool_execution_contracts::{DeferralContext, ToolDeferralPolicy};

const WINDOW: u64 = 20_000;

struct Window {
    value: Option<u64>,
    reads: AtomicU32,
}

impl ContextWindowReader for Window {
    fn effective_context_window(&self, _: &SessionId, _: &ModelRef) -> Option<u64> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.value
    }
}

fn policy(
    enable: Option<&'static str>,
    betas: Option<&'static str>,
    window: Option<u64>,
) -> (EnvToolDeferralPolicy, Arc<Window>) {
    let window = Arc::new(Window {
        value: window,
        reads: AtomicU32::new(0),
    });
    let read = move |name: &str| match name {
        ENABLE_TOOL_SEARCH => enable.map(std::ffi::OsString::from),
        DISABLE_EXPERIMENTAL_BETAS => betas.map(std::ffi::OsString::from),
        _ => None,
    };
    (
        EnvToolDeferralPolicy::with_reader(window.clone(), Arc::new(read)),
        window,
    )
}

fn context() -> (SessionId, ModelRef) {
    (
        SessionId::new("session"),
        ModelRef {
            provider_id: Some("p".to_owned()),
            model_id: "m".into(),
        },
    )
}

/// UT for auto mode when the window cannot be read.
///
/// # Brief
///
/// A missing window cannot prove the volume is below the threshold.
#[test]
fn env_policy_defers_when_window_is_unavailable() {
    let (policy, _) = policy(Some("auto"), None, None);
    let (session, model) = context();
    assert!(policy.should_defer(DeferralContext {
        session_id: &session,
        model: &model,
        deferrable_chars: 0,
    }));
}

/// UT for standard mode never reading the window.
///
/// # Brief
///
/// The mode alone decides, so the reader is not consulted.
#[test]
fn env_policy_standard_does_not_read_window() {
    let (policy, window) = policy(Some("false"), None, Some(WINDOW));
    let (session, model) = context();
    assert!(!policy.should_defer(DeferralContext {
        session_id: &session,
        model: &model,
        deferrable_chars: u64::MAX,
    }));
    assert_eq!(window.reads.load(Ordering::SeqCst), 0);
}

/// UT for always mode never reading the window.
///
/// # Brief
///
/// The mode alone decides, so the reader is not consulted.
#[test]
fn env_policy_always_does_not_read_window() {
    let (policy, window) = policy(Some("1"), None, Some(WINDOW));
    let (session, model) = context();
    assert!(policy.should_defer(DeferralContext {
        session_id: &session,
        model: &model,
        deferrable_chars: 0,
    }));
    assert_eq!(window.reads.load(Ordering::SeqCst), 0);
}
