//! 仅在宿主恢复提交的作用域内携带原尝试，普通请求不能声明这个身份。
use agent_runtime_contracts::execution_and_scheduling::RecoveryKey;
tokio::task_local! { static CLAIM: RecoveryKey; }
pub async fn with_claim<F: std::future::Future>(key: RecoveryKey, future: F) -> F::Output {
    CLAIM.scope(key, future).await
}
pub fn current_claim() -> Option<RecoveryKey> {
    CLAIM.try_with(Clone::clone).ok()
}
