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
    AwaitApproval {
        point: TurnPoint,
        call: String,
        proof: serde_json::Value,
    },
    ResolveApproval(String),
    VerifyApproval {
        digest: String,
        call: String,
        proof: std::sync::Arc<std::sync::OnceLock<serde_json::Value>>,
    },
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

/// Scoped to one prepared invocation. The receipt belongs to the runtime,
/// never to the caller or a serialized ToolCall.
#[derive(Clone)]
pub struct ApprovalBridge(std::sync::Arc<ApprovalState>);

#[derive(Default)]
struct Withdrawal {
    requested: bool,
    action: Option<Box<dyn FnOnce() + Send>>,
}

struct ApprovalState {
    withdrawal: std::sync::Mutex<Withdrawal>,
    resume: Option<serde_json::Value>,
    proof: std::sync::OnceLock<serde_json::Value>,
    deadline: std::sync::OnceLock<std::time::Instant>,
    unsafe_hook: std::sync::atomic::AtomicBool,
    approved: std::sync::atomic::AtomicBool,
    state: std::sync::Mutex<ApprovalStatus>,
    notify: Box<dyn Fn(Option<serde_json::Value>) -> ApprovalStatus + Send + Sync>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ApprovalStatus {
    Initial,
    Pending,
    Resolved,
    Transferred,
    Invalid,
}

impl ApprovalBridge {
    pub fn new(
        resume: Option<serde_json::Value>,
        notify: impl Fn(Option<serde_json::Value>) -> ApprovalStatus + Send + Sync + 'static,
    ) -> Self {
        Self(std::sync::Arc::new(ApprovalState {
            withdrawal: Default::default(),
            resume,
            proof: Default::default(),
            deadline: Default::default(),
            unsafe_hook: Default::default(),
            approved: Default::default(),
            state: std::sync::Mutex::new(ApprovalStatus::Initial),
            notify: Box::new(notify),
        }))
    }

    pub fn resume(&self) -> Option<&serde_json::Value> {
        self.0.resume.as_ref()
    }

    /// Bind the actual tool after current rewrite, validation and before policies.
    /// A restored call must reproduce the original decision before asking again.
    pub fn bind_ask(&self, proof: serde_json::Value, deadline: std::time::Instant) -> bool {
        if self
            .0
            .unsafe_hook
            .load(std::sync::atomic::Ordering::Acquire)
            || self
                .resume()
                .is_some_and(|old| old.get("tool") != Some(&proof))
            || self.0.deadline.set(deadline).is_err()
            || self.0.proof.set(proof).is_err()
        {
            if self.resume().is_some() {
                self.invalidate();
            }
            return false;
        }
        true
    }

    pub fn resume_deadline(&self) -> Option<std::time::Instant> {
        let expiry = self.resume()?.get("expires_ms")?.as_u64()?;
        let now = std::time::Instant::now();
        let epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        let left = std::time::Duration::from_millis(expiry).checked_sub(epoch)?;
        now.checked_add(left).filter(|deadline| *deadline > now)
    }

    pub fn ask_deadline(&self) -> Option<std::time::Instant> {
        self.0.deadline.get().copied()
    }

    pub fn ask_proof(&self) -> Option<&serde_json::Value> {
        if self
            .0
            .unsafe_hook
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return None;
        }
        self.0.proof.get()
    }

    /// Only these built-ins can be re-prepared without losing a previous
    /// process's file baseline, capability handle or background task identity.
    pub fn can_reissue(&self, source: &str, name: &str, input: &serde_json::Value) -> bool {
        match (source, name) {
            ("codeagent/tool/read", "Read") => true,
            ("codeagent/tool/Bash", "Bash") | ("codeagent/tool/PowerShell", "PowerShell") => {
                input
                    .get("run_in_background")
                    .and_then(serde_json::Value::as_bool)
                    == Some(false)
            }
            _ => false,
        }
    }

    /// Handlers with external effects cannot be repeated after transfer.
    pub fn external_hook(&self) -> bool {
        self.0
            .unsafe_hook
            .store(true, std::sync::atomic::Ordering::Release);
        if self.resume().is_some() {
            self.invalidate();
            return false;
        }
        true
    }

    /// The approval store owns the Pending → Approved transition. A reply
    /// losing the journal race cannot authorize a body or a persistent grant.
    pub fn settle_approval(&self, approved: bool) -> bool {
        let Ok(mut state) = self.0.state.lock() else {
            return false;
        };
        if *state != ApprovalStatus::Pending {
            return false;
        }
        *state = (self.0.notify)(None);
        if *state != ApprovalStatus::Resolved {
            return false;
        }
        self.0
            .approved
            .store(approved, std::sync::atomic::Ordering::Release);
        true
    }

    pub fn admitted(&self) -> bool {
        self.status() == ApprovalStatus::Resolved
            && self.0.approved.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn arm(&self, proof: serde_json::Value) -> bool {
        let Ok(mut state) = self.0.state.lock() else {
            return false;
        };
        if *state != ApprovalStatus::Initial {
            return false;
        }
        let result = (self.0.notify)(Some(proof));
        if result == ApprovalStatus::Pending {
            *state = result;
            true
        } else {
            // Lack of a safe point cannot prevent the original invocation.
            // A restored invocation, however, must establish a fresh Ask.
            if self.0.resume.is_some() {
                *state = ApprovalStatus::Invalid;
            }
            false
        }
    }

    /// The request can be withdrawn between publication and waiter setup.
    /// Never enter a service while either of the bridge mutexes is held.
    pub fn on_withdrawal(&self, action: impl FnOnce() + Send + 'static) {
        if let Ok(mut slot) = self.0.withdrawal.lock()
            && !slot.requested
        {
            if slot.action.is_none() {
                slot.action = Some(Box::new(action));
            }
            return;
        }
        action();
    }

    fn withdraw(&self) {
        let action = self.0.withdrawal.lock().ok().and_then(|mut slot| {
            slot.requested = true;
            slot.action.take()
        });
        if let Some(action) = action {
            action();
        }
    }

    pub fn disarm(&self) -> bool {
        let Ok(mut state) = self.0.state.lock() else {
            return false;
        };
        let pending = *state == ApprovalStatus::Pending;
        if pending {
            *state = (self.0.notify)(None);
        }
        let resolved = *state == ApprovalStatus::Resolved
            || (*state == ApprovalStatus::Initial && self.0.resume.is_none());
        drop(state);
        if pending {
            self.withdraw();
        }
        resolved
    }

    pub fn invalidate(&self) {
        if let Ok(mut state) = self.0.state.lock() {
            let pending = *state == ApprovalStatus::Pending;
            if pending {
                *state = (self.0.notify)(None);
            }
            if *state != ApprovalStatus::Transferred {
                *state = ApprovalStatus::Invalid;
            }
            drop(state);
            if pending {
                self.withdraw();
            }
        }
    }

    pub fn status(&self) -> ApprovalStatus {
        self.0.state.lock().map_or(ApprovalStatus::Invalid, |s| *s)
    }
}

tokio::task_local! { static APPROVAL: Option<ApprovalBridge>; }
pub fn approval_bridge() -> Option<ApprovalBridge> {
    APPROVAL.try_with(Clone::clone).ok().flatten()
}
pub async fn with_approval_bridge<F: std::future::Future>(
    bridge: Option<ApprovalBridge>,
    future: F,
) -> F::Output {
    APPROVAL.scope(bridge, future).await
}

/// 只读预检供会话入口在切换权限或触发启动钩子前使用。最终接纳仍由恢复日志事务裁决。
pub trait WorkspaceReview: Send + Sync {
    fn quarantined(
        &self,
        workspace: &str,
    ) -> Result<bool, agent_runtime_contracts::services::execution_and_scheduling::RecoveryError>;
}

pub struct WorkspaceReviewService(pub std::sync::Arc<dyn WorkspaceReview>);

impl cordis_rs::Service for WorkspaceReviewService {
    const NAME: &'static str = "agent_runtime.workspace_review.v1";
}
