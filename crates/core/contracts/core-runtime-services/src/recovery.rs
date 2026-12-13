//! 仅在宿主恢复提交的作用域内携带原尝试，普通请求不能声明这个身份。
use agent_runtime_contracts::execution_and_scheduling::RecoveryKey;
tokio::task_local! { static CLAIM: RecoveryKey; }
pub async fn with_claim<F: std::future::Future>(key: RecoveryKey, future: F) -> F::Output {
    CLAIM.scope(key, future).await
}
pub fn current_claim() -> Option<RecoveryKey> {
    CLAIM.try_with(Clone::clone).ok()
}

const NOTICE: &str = "task-notice-v1-";

/// Terminal task events have one stable identity within their parent session.
/// Keep task names and any untrusted characters out of message identifiers.
pub fn notification_id(task: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{NOTICE}{:x}", Sha256::digest(task.as_bytes()))
}

pub fn is_notification(submission: &str) -> bool {
    submission.strip_prefix(NOTICE).is_some_and(|suffix| {
        suffix.len() == 64 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

/// Durable state immediately before a model request. The receipt is private to
/// the synchronous recovery operation. No client can submit these counters.
#[derive(Clone, Debug)]
pub struct TurnPoint {
    pub digest: String,
    pub turns: u32,
    pub tokens: u64,
    pub tools: u32,
    pub completed_calls: Vec<String>,
}

impl TurnPoint {
    pub fn digest<T: serde::Serialize>(messages: &T) -> Option<String> {
        use sha2::{Digest, Sha256};
        Some(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(messages).ok()?)
        ))
    }
}

#[derive(Clone, Debug)]
pub enum TurnBoundary {
    Prepare(TurnPoint),
    Verify(Option<String>),
    Dispatch,
}

tokio::task_local! { static POINT: TurnBoundary; }

pub fn with_turn_boundary<T>(boundary: TurnBoundary, operation: impl FnOnce() -> T) -> T {
    POINT.sync_scope(boundary, operation)
}

pub fn current_turn_boundary() -> Option<TurnBoundary> {
    POINT.try_with(Clone::clone).ok()
}

/// The runtime stores this correlation tag only on successful, persisted
/// tool results. It carries no arguments, output, authorization or retry grant.
pub const TOOL_RECEIPT_META: &str = "codeagent.tool_receipt_v1";

pub fn tool_receipt(
    session: &str,
    submission: &str,
    attempt: u64,
    run: &str,
    call: &str,
) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(attempt.to_be_bytes());
    for value in [session, submission, run, call] {
        hash.update((value.len() as u64).to_be_bytes());
        hash.update(value.as_bytes());
    }
    format!("{:x}", hash.finalize())
}

/// Host-authenticated work-item request. This context is never decoded from a prompt.
#[derive(Clone)]
pub struct WorkItemTurn {
    pub session: String,
    pub activation: String,
    pub credential_digest: String,
    pub request_id: String,
    pub body_digest: String,
}
tokio::task_local! {static WORK_ITEM: WorkItemTurn;}
pub fn work_item_turn() -> Option<WorkItemTurn> {
    WORK_ITEM.try_with(Clone::clone).ok()
}
pub async fn with_work_item_turn<F: std::future::Future>(
    turn: Option<WorkItemTurn>,
    future: F,
) -> F::Output {
    match turn {
        Some(turn) => WORK_ITEM.scope(turn, future).await,
        None => future.await,
    }
}
